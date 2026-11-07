import type { LocalFileEntryView, LocalFileRootView, LocalFileViewLease } from "../../../../../.tmp/yichen-contracts/index.js";

export type LocalFilesCutSelection = Readonly<{
  owner: object;
  view: LocalFileViewLease;
  entry: LocalFileEntryView;
  displayObservations?: ReadonlyArray<Readonly<{ selector: string; revision: string }>>;
  directory: LocalFileEntryView;
  root: LocalFileRootView;
  release: () => Promise<void>;
}>;

// This is one unpersisted display lease, not an OS clipboard or an effect queue.
// Native mutation admission still proves the source and target independently.
export class LocalFilesCutReference {
  private selection: LocalFilesCutSelection | null = null;
  private operationId: string | null = null;
  private readonly listeners = new Set<() => void>();

  readonly snapshot = (): LocalFilesCutSelection | null => this.selection;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  canRelease(): boolean { return this.selection === null && this.listeners.size === 0; }

  private notify(): void {
    for (const listener of [...this.listeners]) {
      if (!this.listeners.has(listener)) continue;
      try { listener(); } catch { /* Display observers do not own the retained lease. */ }
    }
  }
  private release(selection: LocalFilesCutSelection): void {
    try { void selection.release().catch(() => {}); } catch { /* Native TTL still bounds a failed display close. */ }
  }

  replace(selection: LocalFilesCutSelection): void {
    const previous = this.selection;
    if (previous === selection) return;
    this.selection = selection;
    this.operationId = null;
    if (previous !== null) this.release(previous);
    this.notify();
  }

  clear(selection: LocalFilesCutSelection | null = this.selection): void {
    if (selection === null || selection !== this.selection) return;
    this.selection = null;
    this.operationId = null;
    this.release(selection);
    this.notify();
  }

  clearOwner(owner: object): void {
    if (this.selection?.owner === owner) this.clear();
  }

  associate(selection: LocalFilesCutSelection, operationId: string): void {
    if (selection === this.selection && this.operationId === null) this.operationId = operationId;
  }

  finish(operationId: string): void {
    if (this.operationId === operationId) this.clear();
  }
}

const scopes = new Map<string, LocalFilesCutReference>();

export function scopedLocalFilesCutReference(scope: string): LocalFilesCutReference {
  const previous = scopes.get(scope);
  if (previous !== undefined) return previous;
  if (scopes.size >= 32) {
    const unused = [...scopes].find(([, reference]) => reference.canRelease());
    if (unused === undefined) throw new Error("local_files.limit_exceeded");
    scopes.delete(unused[0]);
  }
  const reference = new LocalFilesCutReference();
  scopes.set(scope, reference);
  return reference;
}
