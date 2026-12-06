import type { LocalFileEffectReceipt } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFileRecycleEntry, LocalFileRecyclePage, LocalFileRecyclePurgeView, LocalFilesRecyclePort } from "../../platform/local-files-recycle-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-mutation-key-lease.js";
import { LocalFilesPendingReferences, localFilesPendingReferences } from "./local-files-pending-reference.js";
import { fileNameValid } from "./local-files-actions-controller.js";

export type RecyclePending = Readonly<{ operationId: string; kind: "restore" | "purge"; label: string }>;
export type RecycleState = Readonly<{
  page: LocalFileRecyclePage | null;
  loading: boolean;
  submitting: boolean;
  querying: boolean;
  pending: RecyclePending | null;
  effect: LocalFileEffectReceipt | null;
  purge: LocalFileRecyclePurgeView | null;
  error: unknown;
}>;
const PAGE_SIZE = 32;
const LABELS = { restore: "恢复回收项目", purge: "永久清理回收项目" } as const;

// Only UI state and bounded original-operation references are retained. Native
// effects own work, cancellation boundaries, receipts, and catalog authority.
export class LocalFilesRecycleController {
  private state: RecycleState = { page: null, loading: false, submitting: false, querying: false,
    pending: null, effect: null, purge: null, error: null };
  private readonly listeners = new Set<() => void>();
  private loadGeneration = 0;

  constructor(private readonly runtime: LocalFilesRecyclePort,
    private readonly operationId: () => string = () => new RemoteMutationKeyLease().keyFor("recycle-effect"),
    private readonly references?: LocalFilesPendingReferences, private readonly scope = "test-recycle") {
    if (runtime.source !== "native_owner") throw new Error("local_files.denied");
    const pending = references?.get(scope);
    if (pending !== null && pending !== undefined) {
      const kind = pending.label === LABELS.purge ? "purge" : pending.label === LABELS.restore ? "restore" : null;
      if (kind === null) throw new Error("local_files.recovery_reference_invalid");
      this.state = { ...this.state, pending: { operationId: pending.operationId, label: pending.label, kind } };
    }
  }

  readonly snapshot = (): RecycleState => this.state;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  canRelease(): boolean { return this.listeners.size === 0 && !this.state.submitting && !this.state.querying && this.state.pending === null; }

  private update(patch: Partial<RecycleState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of [...this.listeners]) {
      if (!this.listeners.has(listener)) continue;
      try { listener(); } catch { /* Display observers cannot change native work. */ }
    }
  }

  async load(after: string | null = null): Promise<void> {
    const generation = ++this.loadGeneration;
    this.update({ loading: true, error: null });
    try {
      const page = await this.runtime.list(after, PAGE_SIZE);
      if (generation === this.loadGeneration) this.update({ page });
    } catch (error) { if (generation === this.loadGeneration) this.update({ error }); }
    finally { if (generation === this.loadGeneration) this.update({ loading: false }); }
  }

  private accept(effect: LocalFileEffectReceipt, purge: LocalFileRecyclePurgeView | null): boolean {
    if (this.state.pending?.operationId !== effect.operation_id) return false;
    const terminal = purge === null ? ["applied", "partial", "rejected", "restored"].includes(effect.state)
      : purge.receipt.outcome !== null && purge.receipt.outcome.state !== "reconcile_required";
    let cleared = terminal;
    if (terminal) {
      try { this.references?.finish(this.scope, effect.operation_id); }
      catch { cleared = false; }
    }
    this.update({ effect, purge, pending: cleared ? null : this.state.pending,
      error: terminal && !cleared ? new Error("local_files.recovery_reference_unavailable") : null });
    return terminal;
  }

  async submit(entry: LocalFileRecycleEntry, kind: "restore" | "purge",
    destination?: Readonly<{ parent_ref: string; name: string }>): Promise<boolean> {
    if (this.state.submitting || this.state.querying || this.state.pending !== null || entry.availability !== "available" ||
      !this.state.page?.entries.some(current => current.recycle_id === entry.recycle_id && current.revision === entry.revision) ||
      destination !== undefined && (kind !== "restore" || !/^[a-f0-9]{64}$/.test(destination.parent_ref) || !fileNameValid(destination.name))) return false;
    let operationId: string;
    try {
      operationId = this.operationId();
      this.references?.retain({ scope: this.scope, operationId, label: LABELS[kind] });
    } catch (error) { this.update({ error }); return false; }
    this.update({ submitting: true, pending: { operationId, kind, label: LABELS[kind] }, effect: null, purge: null, error: null });
    const request = { operation_id: operationId, recycle_id: entry.recycle_id, expected_revision: entry.revision };
    try {
      let confirmed: boolean;
      if (kind === "purge") {
        const view = await this.runtime.purge(request);
        confirmed = this.accept(view.receipt.effect, view);
      } else {
        confirmed = this.accept(await (destination === undefined ? this.runtime.restoreOriginal(request)
          : this.runtime.restore({ ...request, ...destination })), null);
      }
      if (confirmed) await this.load();
      return confirmed;
    } catch (error) { this.update({ error }); return false; }
    finally { this.update({ submitting: false }); }
  }

  async query(): Promise<boolean> {
    const pending = this.state.pending;
    if (pending === null || this.state.querying) return false;
    this.update({ querying: true, error: null });
    try {
      const result = pending.kind === "purge" ? await this.runtime.lookupPurge(pending.operationId)
        : await this.runtime.lookupEffect(pending.operationId);
      if (result === null) { this.update({ error: new Error("local_files.effect_uncertain") }); return false; }
      const terminal = pending.kind === "purge"
        ? this.accept((result as LocalFileRecyclePurgeView).receipt.effect, result as LocalFileRecyclePurgeView)
        : this.accept(result as LocalFileEffectReceipt, null);
      if (terminal) await this.load();
      return terminal;
    } catch (error) { this.update({ error }); return false; }
    finally { this.update({ querying: false }); }
  }

  async cancel(): Promise<void> {
    const pending = this.state.pending;
    if (pending?.kind !== "purge" || this.state.querying) return;
    this.update({ querying: true, error: null });
    try {
      const current = await this.runtime.lookupPurge(pending.operationId);
      if (current === null) { this.update({ error: new Error("local_files.effect_uncertain") }); return; }
      if (this.accept(current.receipt.effect, current)) { await this.load(); return; }
      if (current.receipt.outcome !== null || current.receipt.cancellation_requested) return;
      const result = await this.runtime.cancelPurge(pending.operationId, current.revision);
      if (this.accept(result.receipt.effect, result)) await this.load();
    } catch (error) { this.update({ error }); }
    finally { this.update({ querying: false }); }
  }
}

const controllers = new Map<string, LocalFilesRecycleController>();
export function retainedLocalFilesRecycleController(scope: string, runtime: LocalFilesRecyclePort): LocalFilesRecycleController {
  const previous = controllers.get(scope);
  if (previous !== undefined) return previous;
  if (controllers.size >= 32) {
    const releasable = [...controllers].find(([, controller]) => controller.canRelease());
    if (releasable === undefined) throw new Error("local_files.recovery_reference_full");
    controllers.delete(releasable[0]);
  }
  const controller = new LocalFilesRecycleController(runtime, undefined, localFilesPendingReferences(), scope);
  controllers.set(scope, controller);
  return controller;
}
