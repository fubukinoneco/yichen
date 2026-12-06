import type { LocalFileMutation, LocalFileMutationSubmission } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesActionsPort } from "../../platform/local-files-actions-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-mutation-key-lease.js";
import type { LocalFilesBrowseState } from "./local-files-controller.js";
import { LocalFilesPendingReferences, localFilesPendingReferences } from "./local-files-pending-reference.js";
import { fileMutationSupported } from "./local-files-presentation.js";
import type { LocalFilesCutSelection } from "./local-files-cut-reference.js";

export type LocalFileActionIntent =
  | Readonly<{ kind: "create_file"; name: string }>
  | Readonly<{ kind: "mkdir"; name: string }>
  | Readonly<{ kind: "rename"; entryRef: string; name: string }>
  | Readonly<{ kind: "delete"; entryRef: string }>
  | Readonly<{ kind: "move"; source: LocalFilesCutSelection }>;
export type LocalFilePendingAction = Readonly<{ operationId: string; label: string }>;
export type LocalFileActionState = Readonly<{
  phase: "idle" | "submitting" | "recovering";
  pending: LocalFilePendingAction | null;
  receipt: LocalFileMutationSubmission | null;
  error: unknown;
}>;

export function fileNameValid(name: string): boolean {
  return name.trim().length > 0 && name !== "." && name !== ".." && !/[\\/\u0000-\u001f]/.test(name);
}

export function prepareFileAction(state: LocalFilesBrowseState, intent: LocalFileActionIntent): LocalFileMutation | null {
  const parent = state.directory;
  if (state.phase !== "idle" || state.error !== null || parent === null || state.page === null || state.page.directory_ref !== parent.entry_ref) return null;
  if (intent.kind === "move") {
    const { source } = intent;
    const root = state.resolvedRoot;
    if (root === null || root.availability !== "available" || source.root.availability !== "available" ||
      !fileMutationSupported(source.entry, "move_rename") || !parent.allowed_actions.includes("move_rename")) return null;
    return { kind: "move_rename", source_ref: source.entry.entry_ref, expected_revision: source.entry.revision,
      parent_ref: parent.entry_ref, name: source.entry.display_name };
  }
  if (intent.kind === "create_file" || intent.kind === "mkdir") {
    return fileMutationSupported(parent, intent.kind) && fileNameValid(intent.name)
      ? { kind: intent.kind, parent_ref: parent.entry_ref, name: intent.name } : null;
  }
  const entry = state.page.entries.find(item => item.entry_ref === intent.entryRef);
  if (entry === undefined) return null;
  if (intent.kind === "delete") return fileMutationSupported(entry, "delete")
    ? { kind: "delete", entry_ref: entry.entry_ref, expected_revision: entry.revision } : null;
  return fileMutationSupported(entry, "move_rename") && parent.allowed_actions.includes("move_rename") &&
    fileNameValid(intent.name) && intent.name !== entry.display_name
    ? { kind: "move_rename", source_ref: entry.entry_ref, expected_revision: entry.revision,
      parent_ref: parent.entry_ref, name: intent.name } : null;
}

const LABELS: Record<LocalFileActionIntent["kind"], string> = {
  create_file: "创建文件", mkdir: "创建文件夹", rename: "重命名", delete: "移入应用回收区", move: "移动",
};

// This controller holds display metadata only. The native effect ledger owns
// accepted work; detach neither cancels it nor retries a mutation.
export class LocalFilesActionsController {
  private state: LocalFileActionState = { phase: "idle", pending: null, receipt: null, error: null };
  private readonly listeners = new Set<() => void>();

  constructor(private runtime: LocalFilesActionsPort,
    private readonly operationId: () => string = () => new RemoteMutationKeyLease().keyFor("local-file-effect"),
    private readonly references?: LocalFilesPendingReferences,
    private readonly scope = "test") {
    const pending = references?.get(scope);
    if (pending !== null && pending !== undefined) this.state = { ...this.state,
      pending: { operationId: pending.operationId, label: pending.label } };
  }

  readonly snapshot = (): LocalFileActionState => this.state;
  useRuntime(runtime: LocalFilesActionsPort): void { this.runtime = runtime; }
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  canRelease(): boolean { return this.listeners.size === 0 && this.state.phase === "idle" && this.state.pending === null; }

  private update(patch: Partial<LocalFileActionState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of [...this.listeners]) {
      if (!this.listeners.has(listener)) continue;
      try { listener(); } catch { /* A display observer cannot alter a native effect. */ }
    }
  }

  private accept(receipt: LocalFileMutationSubmission): boolean {
    const confirmed = this.state.receipt;
    if (confirmed?.operation_id === receipt.operation_id && ["applied", "partial", "rejected", "restored"].includes(confirmed.state)) receipt = confirmed;
    const terminal = ["applied", "partial", "rejected", "restored"].includes(receipt.state);
    if (!terminal && confirmed?.operation_id === receipt.operation_id && receipt.accepted_transfer == null &&
      confirmed.accepted_transfer != null) receipt = { ...receipt, accepted_transfer: confirmed.accepted_transfer };
    const accepted = receipt.accepted_transfer !== undefined && receipt.accepted_transfer !== null;
    let referenceCleared = terminal || accepted;
    if (terminal || accepted) {
      // A display-storage error cannot turn a confirmed effect into a resend.
      try { this.references?.finish(this.scope, receipt.operation_id); } catch { referenceCleared = false; }
    }
    this.update({ receipt, pending: referenceCleared ? null : this.state.pending,
      error: (terminal || accepted) && !referenceCleared ? new Error("local_files.recovery_reference_unavailable") : null });
    return receipt.state === "applied" || accepted;
  }

  async submit(state: LocalFilesBrowseState, intent: LocalFileActionIntent): Promise<boolean> {
    if (this.state.phase !== "idle" || this.state.pending !== null) return false;
    const mutation = prepareFileAction(state, intent);
    if (mutation === null) return false;
    let operationId: string;
    try {
      operationId = this.operationId();
      this.references?.retain({ scope: this.scope, operationId, label: LABELS[intent.kind] });
    }
    catch (error) { this.update({ error }); return false; }
    this.update({ phase: "submitting", pending: { operationId, label: LABELS[intent.kind] }, receipt: null, error: null });
    try { return this.accept(await this.runtime.mutate({ operation_id: operationId, mutation })); }
    catch (error) { this.update({ error }); return false; }
    finally { this.update({ phase: "idle" }); }
  }

  async recover(): Promise<boolean> {
    if (this.state.phase !== "idle" || this.state.pending === null) return false;
    const pending = this.state.pending;
    this.update({ phase: "recovering", error: null });
    try {
      const receipt = await this.runtime.lookup(pending.operationId);
      if (receipt === null) return false;
      const confirmed = this.state.receipt;
      const alreadyConfirmed = confirmed?.operation_id === receipt.operation_id &&
        (["applied", "partial", "rejected", "restored"].includes(confirmed.state) || confirmed.accepted_transfer != null);
      if (!["applied", "partial", "rejected", "restored"].includes(receipt.state) && !alreadyConfirmed && this.runtime.lookupAccepted !== undefined) {
        const task = await this.runtime.lookupAccepted(pending.operationId);
        if (task !== null) return this.accept({ ...receipt, accepted_transfer: task });
      }
      return this.accept(receipt);
    } catch (error) { this.update({ error }); return false; }
    finally { this.update({ phase: "idle" }); }
  }
}

const controllers = new Map<string, LocalFilesActionsController>();

export function retainedLocalFilesActionsController(scope: string, runtime: LocalFilesActionsPort): LocalFilesActionsController {
  const previous = controllers.get(scope);
  if (previous !== undefined) { previous.useRuntime(runtime); return previous; }
  if (controllers.size >= 32) {
    const releasable = [...controllers].find(([, value]) => value.canRelease());
    if (releasable === undefined) throw new Error("local_files.recovery_reference_full");
    controllers.delete(releasable[0]);
  }
  const controller = new LocalFilesActionsController(runtime, undefined, localFilesPendingReferences(), scope);
  controllers.set(scope, controller);
  return controller;
}
