import type { WorkspacePixelRoomMapBinding } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";
import type { ServerPixelRoomRuntimePorts } from "./server-pixel-room-runtime-port.js";
import { createServerWorldRuntime } from "./server-pixel-room-world-runtime.js";
import { SessionPixelRoomViews, type PixelViewLease } from "./session-pixel-room-views.js";

type Selection = Readonly<{ workspaceId: string; binding: WorkspacePixelRoomMapBinding | null }>;

export class ServerPixelRoomViews {
  readonly #views: SessionPixelRoomViews<Selection>;
  #opening = 0;
  #selectedAt = 0;
  #selectedScope: string | null = null;

  constructor(readonly ports: ServerPixelRoomRuntimePorts) {
    this.#views = new SessionPixelRoomViews(
      (selection) => createServerWorldRuntime(selection.workspaceId, ports, selection.binding),
      (selection) => JSON.stringify([ports.runtimeKey, selection.workspaceId, selection.binding]),
    );
  }

  async open(workspaceId: string, viewId: string, signal: AbortSignal): Promise<PixelViewLease> {
    const opening = ++this.#opening;
    const binding = await this.ports.boundMaps?.capture(workspaceId, signal) ?? null;
    signal.throwIfAborted();
    const selection = { workspaceId, binding: binding === null ? null : structuredClone(binding) };
    const scope = JSON.stringify([this.ports.runtimeKey, selection.workspaceId, selection.binding]);
    if (opening < this.#selectedAt && scope !== this.#selectedScope) throw new Error("remote.request_context_changed");
    if (opening >= this.#selectedAt) {
      this.#selectedAt = opening;
      this.#selectedScope = scope;
      this.#views.select([selection]);
    }
    return this.#views.open(selection, viewId, signal);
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
