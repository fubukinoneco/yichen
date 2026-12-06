import type { ComponentLayout, ComponentOpenRequest, ComponentProjection, Selection } from "./native.js";

export function componentRequestKey(request: ComponentOpenRequest): string {
  return JSON.stringify([request.component_id, request.component_version, request.view_id, request.viewport_style_id, request.canonical_file_media_seed ?? null]);
}

export type ComponentViewPort = Readonly<{
  open: (selection: Selection, request: ComponentOpenRequest, layout: ComponentLayout) => Promise<ComponentProjection>;
  layout: (portId: string, layout: ComponentLayout) => Promise<void>;
  detach: (portId: string) => Promise<void>;
}>;

export type ComponentViewState = Readonly<{
  phase: "idle" | "opening" | "open" | "failed" | "unknown" | "closed";
  descriptor?: ComponentProjection;
  error?: unknown;
}>;

function uncertain(error: unknown): boolean {
  return error === "remote.mutation_outcome_unknown" || error === "remote.effect_unknown" ||
    error === "remote.mutation_effect_uncertain";
}

/** Owns one display port, not a Host instance or its accepted business work. */
export class ComponentViewSession {
  private state: ComponentViewState = { phase: "idle" };
  private readonly listeners = new Set<(state: ComponentViewState) => void>();
  private closed = false;
  private latestLayout: ComponentLayout | undefined;
  private layoutRevision = 0;
  private appliedLayoutRevision = -1;
  private layoutPending = false;

  constructor(
    private readonly port: ComponentViewPort,
    private readonly selection: Selection,
    private readonly request: ComponentOpenRequest,
    private readonly cleanupFailed: (portId: string, error: unknown) => void,
  ) {
    this.selection = Object.freeze({ ...selection });
    this.request = Object.freeze({ ...request, ...(request.canonical_file_media_seed ? { canonical_file_media_seed: Object.freeze({ ...request.canonical_file_media_seed }) } : {}) });
  }

  snapshot(): ComponentViewState { return this.state; }

  subscribe(listener: (state: ComponentViewState) => void): () => void {
    this.listeners.add(listener);
    listener(this.state);
    return () => { this.listeners.delete(listener); };
  }

  private publish(state: ComponentViewState): void {
    this.state = state;
    for (const listener of this.listeners) listener(state);
  }

  async open(layout: ComponentLayout): Promise<void> {
    if (this.closed || !["idle", "failed"].includes(this.state.phase)) return;
    this.latestLayout = { ...layout };
    this.layoutRevision += 1;
    const openingLayoutRevision = this.layoutRevision;
    this.publish({ phase: "opening" });
    try {
      const descriptor = await this.port.open(this.selection, this.request, { ...layout });
      if (this.closed) { await this.detach(descriptor.port_id); return; }
      if (descriptor.binding.component_id !== this.request.component_id ||
        descriptor.binding.component_version !== this.request.component_version ||
        descriptor.binding.instance_id !== descriptor.instance_id ||
        (this.request.view_id !== null && descriptor.binding.view_id !== this.request.view_id) ||
        (this.request.viewport_style_id !== null && descriptor.binding.viewport_style_id !== this.request.viewport_style_id)) {
        await this.detach(descriptor.port_id);
        this.publish({ phase: "unknown", error: "remote.capability_response_binding_invalid" });
        return;
      }
      this.publish({ phase: "open", descriptor });
      this.appliedLayoutRevision = openingLayoutRevision;
      await this.flushLayout();
    } catch (error) {
      if (!this.closed) this.publish({ phase: uncertain(error) ? "unknown" : "failed", error });
    }
  }

  setLayout(layout: ComponentLayout): void {
    if (this.closed) return;
    const next = { ...layout };
    if (this.latestLayout && Object.keys(next).every((key) =>
      next[key as keyof ComponentLayout] === this.latestLayout?.[key as keyof ComponentLayout])) return;
    this.latestLayout = next;
    this.layoutRevision += 1;
    void this.flushLayout();
  }

  private async flushLayout(): Promise<void> {
    if (this.layoutPending || this.closed || this.state.phase !== "open" || !this.latestLayout ||
      this.appliedLayoutRevision === this.layoutRevision) return;
    this.layoutPending = true;
    try {
      while (!this.closed && this.state.descriptor && this.latestLayout) {
        const revision = this.layoutRevision;
        const descriptor = this.state.descriptor;
        await this.port.layout(descriptor.port_id, { ...this.latestLayout });
        this.appliedLayoutRevision = revision;
        if (this.closed || revision === this.layoutRevision) break;
      }
    } catch (error) {
      if (!this.closed) this.publish({ ...this.state, error });
    } finally { this.layoutPending = false; }
  }

  private async detach(portId: string): Promise<void> {
    try { await this.port.detach(portId); }
    catch (error) { this.cleanupFailed(portId, error); }
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    const descriptor = this.state.descriptor;
    this.publish({ phase: "closed" });
    this.listeners.clear();
    if (descriptor) void this.detach(descriptor.port_id);
    // An in-flight open keeps its original native ownership and detaches its own late result.
  }
}

/** Retains only display handles awaiting their original native destructor. */
export class ComponentViewRetirements {
  private readonly handles = new Set<string>();
  private pending = false;

  retain(portId: string): void { this.handles.add(portId); }
  count(): number { return this.handles.size; }

  async retry(detach: ComponentViewPort["detach"], failed: (error: unknown) => void): Promise<void> {
    if (this.pending) return;
    this.pending = true;
    try {
      for (const portId of [...this.handles]) {
        try { await detach(portId); this.handles.delete(portId); }
        catch (error) { failed(error); }
      }
    } finally { this.pending = false; }
  }
}
