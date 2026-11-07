import type { WorkspaceTransferTaskView } from "../../../../../.tmp/yichen-contracts/index.js";
import { sameTransferIdentity, type WorkspaceTransferRuntimePort } from "../../platform/workspace-transfer-runtime.js";
import { LocalFilesPendingReferences, localFilesPendingReferences, type LocalFileOperationReference } from "./local-files-pending-reference.js";

type Direction = "upload" | "download";
type QueryPort = Pick<WorkspaceTransferRuntimePort, "queue" | "query">;
export type FileTransferReferenceState = Readonly<{
  pending: LocalFileOperationReference | null;
  phase: "idle" | "submitting" | "recovering";
  confirmed: WorkspaceTransferTaskView | null;
  error: unknown;
}>;
const labels = { upload: "上传文件", download: "下载文件" } as const;

// A display association only. Existing native owners retain the work and all
// source capabilities; reopening a view can only query this original operation.
export class LocalFilesTransferReference {
  private state: FileTransferReferenceState;
  private readonly listeners = new Set<() => void>();
  private after = 0;

  constructor(private readonly references: LocalFilesPendingReferences, private readonly scope: string,
    private readonly workspaceId: string, private runtime: QueryPort) {
    const pending = references.get(scope);
    if (pending !== null && pending.label !== labels.upload && pending.label !== labels.download) throw new Error("local_files.recovery_reference_invalid");
    this.state = { pending, phase: "idle", confirmed: null, error: null };
  }
  readonly snapshot = (): FileTransferReferenceState => this.state;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  useRuntime(runtime: QueryPort): void { this.runtime = runtime; }
  canRelease(): boolean { return this.listeners.size === 0 && this.state.phase === "idle" && this.state.pending === null; }
  private update(patch: Partial<FileTransferReferenceState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of [...this.listeners]) {
      try { listener(); } catch { /* Display observers cannot affect native work. */ }
    }
  }
  private accept(view: WorkspaceTransferTaskView): void {
    const pending = this.state.pending;
    if (pending === null || view.workspace_id !== this.workspaceId || view.task.identity.source_id !== this.workspaceId ||
      view.task.identity.idempotency_key !== pending.operationId || view.task.category !== "file" ||
      labels[view.task.direction as Direction] !== pending.label || view.task.accepted_sequence <= 0) {
      throw new Error("remote.response_binding_invalid");
    }
    // Cleanup failure retains a confirmed association, never invalidates the
    // business receipt or enables a second submission.
    let error: unknown = null;
    try { this.references.finish(this.scope, pending.operationId); }
    catch (cause) { error = cause; }
    this.after = 0;
    this.update({ confirmed: view, pending: error === null ? null : pending, error });
  }
  async submit(direction: Direction, operationId: string, send: () => Promise<WorkspaceTransferTaskView>): Promise<WorkspaceTransferTaskView> {
    if (this.state.phase !== "idle" || this.state.pending !== null) throw new Error("local_files.effect_uncertain");
    const pending = { scope: this.scope, operationId, label: labels[direction] };
    try { this.references.retain(pending); }
    catch (error) { this.update({ error }); throw error; }
    this.update({ pending, phase: "submitting", confirmed: null, error: null });
    try {
      const view = await send();
      this.accept(view);
      return view;
    } catch (error) { this.update({ error }); throw error; }
    finally { this.update({ phase: "idle" }); }
  }
  async recover(): Promise<boolean> {
    if (this.state.phase !== "idle" || this.state.pending === null) return false;
    const pending = this.state.pending;
    this.update({ phase: "recovering", error: null });
    try {
      if (this.state.confirmed !== null) { this.accept(this.state.confirmed); return true; }
      // Each explicit check has a bounded page budget. Preserve the cursor for
      // the next check, but never treat absence as permission to re-enqueue.
      for (let pageIndex = 0; pageIndex < 8; pageIndex++) {
        const page = await this.runtime.queue({ workspace_id: this.workspaceId, after_sequence: this.after, limit: 128 });
        if (page.workspace_id !== this.workspaceId || page.tasks.length > 128 ||
          page.next_sequence !== null && (!Number.isSafeInteger(page.next_sequence) || page.next_sequence <= this.after)) throw new Error("remote.response_binding_invalid");
        const matches = page.tasks.filter(task => task.identity.idempotency_key === pending.operationId);
        if (matches.length > 1) throw new Error("remote.response_binding_invalid");
        if (matches[0] !== undefined) {
          const view = await this.runtime.query({ workspace_id: this.workspaceId, identity: matches[0].identity });
          if (!sameTransferIdentity(view.task.identity, matches[0].identity)) throw new Error("remote.response_binding_invalid");
          this.accept(view);
          return true;
        }
        this.after = page.next_sequence ?? 0;
        if (page.next_sequence === null) return false;
      }
      return false;
    } catch (error) { this.update({ error }); return false; }
    finally { this.update({ phase: "idle" }); }
  }
}

const controllers = new Map<string, LocalFilesTransferReference>();
export function retainedLocalFilesTransferReference(scope: string, workspaceId: string, runtime: QueryPort): LocalFilesTransferReference {
  const key = JSON.stringify([scope, workspaceId, "file-transfer"]);
  const previous = controllers.get(key);
  if (previous !== undefined) { previous.useRuntime(runtime); return previous; }
  if (controllers.size >= 32) {
    const releasable = [...controllers].find(([, value]) => value.canRelease());
    if (releasable === undefined) throw new Error("local_files.recovery_reference_full");
    controllers.delete(releasable[0]);
  }
  const controller = new LocalFilesTransferReference(localFilesPendingReferences(), key, workspaceId, runtime);
  controllers.set(key, controller);
  return controller;
}
