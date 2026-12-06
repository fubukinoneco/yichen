import type { LocalFileDirectoryTargetsPage, LocalFileDirectoryTargetsRequest, LocalFileEntryView,
  LocalFileListPage, LocalFileListRequest, LocalFilePublishedEntriesPage, LocalFilePublishedEntriesRequest,
  LocalFilePublishedEntrySelector, UnifiedTransferIdentity, WorkspaceTransferCancelDownloadRequest,
  WorkspaceTransferQueuePage, WorkspaceTransferQueueRequest, WorkspaceTransferTaskRequest, WorkspaceTransferTaskView,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesRead, LocalFilesResult, Selection } from "./native.js";

export interface FileTransferNativePort {
  localFilesRead(selection: Selection, read: LocalFilesRead): Promise<LocalFilesResult>;
  transferQueue(selection: Selection, request: WorkspaceTransferQueueRequest): Promise<WorkspaceTransferQueuePage>;
  transferQuery(selection: Selection, request: WorkspaceTransferTaskRequest): Promise<WorkspaceTransferTaskView>;
  transferCancelDownload(selection: Selection, request: WorkspaceTransferCancelDownloadRequest): Promise<WorkspaceTransferTaskView>;
}

export interface FileTransferPort {
  readonly nativeBytesAvailable: false;
  publishedEntries(request: LocalFilePublishedEntriesRequest): Promise<LocalFilePublishedEntriesPage>;
  directoryTargets(request: LocalFileDirectoryTargetsRequest): Promise<LocalFileDirectoryTargetsPage>;
  enterPublishedEntry(selector: LocalFilePublishedEntrySelector): Promise<LocalFileEntryView>;
  list(request: LocalFileListRequest): Promise<LocalFileListPage>;
  queue(afterSequence: number, limit?: number): Promise<WorkspaceTransferQueuePage>;
  query(identity: UnifiedTransferIdentity): Promise<WorkspaceTransferTaskView>;
  cancelDownload(view: WorkspaceTransferTaskView): Promise<WorkspaceTransferTaskView>;
  dispose(): void;
}

export function createFileTransferPort(selected: Selection, broker: FileTransferNativePort): FileTransferPort {
  const selection = Object.freeze({ ...selected });
  let active = true;
  function checkCurrent(): void {
    if (!active) throw "remote.request_context_changed";
  }
  function identityForSource(identity: UnifiedTransferIdentity): UnifiedTransferIdentity {
    checkCurrent();
    if (identity.source_id !== selection.workspace_id) throw "remote.request_context_changed";
    return Object.freeze({ ...identity });
  }
  function matchesIdentity(left: UnifiedTransferIdentity, right: UnifiedTransferIdentity): boolean {
    return left.protocol_version === right.protocol_version && left.source_id === right.source_id
      && left.transfer_id === right.transfer_id && left.idempotency_key === right.idempotency_key;
  }
  async function metadata(read: LocalFilesRead): Promise<LocalFilesResult> {
    checkCurrent();
    const result = await broker.localFilesRead(selection, read);
    checkCurrent();
    if (result.kind !== read.kind) throw "remote.resource_response_binding_invalid";
    return result;
  }
  return Object.freeze({
    nativeBytesAvailable: false,
    async publishedEntries(request) {
      const result = await metadata({ kind: "published_entries", request: { ...request } });
      if (result.kind !== "published_entries") throw "remote.resource_response_binding_invalid";
      return result.page;
    },
    async directoryTargets(request) {
      const result = await metadata({ kind: "directory_targets", request: { ...request } });
      if (result.kind !== "directory_targets") throw "remote.resource_response_binding_invalid";
      return result.page;
    },
    async enterPublishedEntry(selector) {
      const result = await metadata({ kind: "enter_published_entry", request: { selector: { ...selector } } });
      if (result.kind !== "enter_published_entry") throw "remote.resource_response_binding_invalid";
      return result.entry;
    },
    async list(request) {
      const result = await metadata({ kind: "list", request: { ...request } });
      if (result.kind !== "list") throw "remote.resource_response_binding_invalid";
      return result.page;
    },
    async queue(afterSequence, limit = 32) {
      checkCurrent();
      const page = await broker.transferQueue(selection, { workspace_id: selection.workspace_id, after_sequence: afterSequence, limit });
      checkCurrent();
      if (page.workspace_id !== selection.workspace_id) throw "remote.response_binding_invalid";
      return page;
    },
    async query(identity) {
      const original = identityForSource(identity);
      const view = await broker.transferQuery(selection, { workspace_id: selection.workspace_id, identity: original });
      checkCurrent();
      if (view.workspace_id !== selection.workspace_id || !matchesIdentity(view.task.identity, original)) throw "remote.response_binding_invalid";
      return view;
    },
    async cancelDownload(view) {
      const identity = identityForSource(view.task.identity);
      if (view.workspace_id !== selection.workspace_id) throw "remote.request_context_changed";
      if (!view.task.can_cancel || view.task.direction !== "download") throw "transfer.denied";
      // Unknown replies stay on this original task. No retry or Enqueue lives here.
      const result = await broker.transferCancelDownload(selection, { workspace_id: selection.workspace_id, identity, expected_revision: view.task.revision });
      if (!active || result.workspace_id !== selection.workspace_id || !matchesIdentity(result.task.identity, identity)) throw "remote.mutation_effect_uncertain";
      return result;
    },
    dispose() { active = false; },
  } satisfies FileTransferPort);
}
