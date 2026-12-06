import type { WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView, WorkspaceTransferUploadRequest } from "../../../../.tmp/yichen-contracts/index.js";
import type { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.js";
import type { Selection } from "./native.js";

// A trusted shell supplies this finite native owner. Metadata components do not.
export interface FileBytesPort {
  upload(request: WorkspaceTransferUploadRequest): Promise<WorkspaceTransferTaskView>;
  download(request: WorkspaceTransferDownloadRequest): Promise<WorkspaceTransferTaskView>;
}

export interface FileBytesNativeBroker {
  transferUpload(selection: Selection, request: WorkspaceTransferUploadRequest): Promise<WorkspaceTransferTaskView>;
  transferDownload(selection: Selection, request: WorkspaceTransferDownloadRequest): Promise<WorkspaceTransferTaskView>;
}

export function createFileBytesPort(selected: Selection, broker: FileBytesNativeBroker): FileBytesPort {
  const selection = Object.freeze({ ...selected });
  function checkSource(workspaceId: string) {
    if (workspaceId !== selection.workspace_id) throw "remote.request_context_changed";
  }
  function completed(view: WorkspaceTransferTaskView, direction: "upload" | "download", expectedBytes?: number) {
    if (view.workspace_id !== selection.workspace_id || view.task.identity.source_id !== selection.workspace_id
      || view.task.category !== "file" || view.task.direction !== direction || view.task.state !== "completed" || !view.receipt
      || !/^[0-9a-f]{64}$/.test(view.receipt.sha256)
      || view.receipt.size_bytes !== view.task.total_bytes || (expectedBytes !== undefined && view.receipt.size_bytes !== expectedBytes))
      throw "remote.mutation_effect_uncertain";
    return view;
  }
  return Object.freeze({
    async upload(request: WorkspaceTransferUploadRequest) {
      checkSource(request.workspace_id);
      return completed(await broker.transferUpload(selection, Object.freeze({ ...request })), "upload");
    },
    async download(request: WorkspaceTransferDownloadRequest) {
      checkSource(request.workspace_id);
      return completed(await broker.transferDownload(selection, Object.freeze({ ...request })), "download", request.expected_total_bytes);
    },
  });
}

export function originalFileUpload(port: FileBytesPort, input: Omit<WorkspaceTransferUploadRequest, "operation_id">) {
  const draft = Object.freeze({ ...input }), signature = JSON.stringify(["file_upload", draft]);
  return (lease: RemoteMutationKeyLease) => port.upload(Object.freeze({ ...draft, operation_id: lease.keyFor(signature) }));
}

export function originalFileDownload(port: FileBytesPort, input: Omit<WorkspaceTransferDownloadRequest, "operation_id">) {
  const draft = Object.freeze({ ...input }), signature = JSON.stringify(["file_download", draft]);
  return (lease: RemoteMutationKeyLease) => port.download(Object.freeze({ ...draft, operation_id: lease.keyFor(signature) }));
}
