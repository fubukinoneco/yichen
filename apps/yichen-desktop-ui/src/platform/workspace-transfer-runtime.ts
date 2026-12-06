import type {
  TransferTaskStatus,
  UnifiedTransferIdentity,
  WorkspaceTransferCancelDownloadRequest,
  WorkspaceTransferDownloadRequest,
  WorkspaceTransferQueuePage,
  WorkspaceTransferQueueRequest,
  WorkspaceTransferTaskRequest,
  WorkspaceTransferTaskView,
  WorkspaceTransferUploadRequest,
} from "../../../../.tmp/yichen-contracts/index.js";

import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export interface WorkspaceTransferRuntimePort {
  queue(request: WorkspaceTransferQueueRequest): Promise<WorkspaceTransferQueuePage>;
  query(request: WorkspaceTransferTaskRequest): Promise<WorkspaceTransferTaskView>;
  cancelDownload(request: WorkspaceTransferCancelDownloadRequest): Promise<WorkspaceTransferTaskView>;
}

export interface WorkspaceFileTransferRuntimePort extends WorkspaceTransferRuntimePort {
  upload(request: WorkspaceTransferUploadRequest): Promise<WorkspaceTransferTaskView>;
  download(request: WorkspaceTransferDownloadRequest): Promise<WorkspaceTransferTaskView>;
}

type CommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

function invalidResponse(): never {
  throw new DesktopRuntimeError("remote.response_binding_invalid", "workspace-transfer");
}

export function sameTransferIdentity(
  actual: UnifiedTransferIdentity,
  expected: UnifiedTransferIdentity,
): boolean {
  return actual.protocol_version === expected.protocol_version &&
    actual.source_id === expected.source_id &&
    actual.transfer_id === expected.transfer_id &&
    actual.idempotency_key === expected.idempotency_key;
}

function checkTask(task: TransferTaskStatus, workspaceId: string): void {
  if (task.identity.source_id !== workspaceId ||
    !Number.isSafeInteger(task.accepted_sequence) || task.accepted_sequence <= 0 ||
    !Number.isSafeInteger(task.revision) || task.revision <= 0 ||
    !Number.isSafeInteger(task.total_bytes) || task.total_bytes < 0 ||
    !Number.isSafeInteger(task.verified_bytes) || task.verified_bytes < 0 || task.verified_bytes > task.total_bytes ||
    !Number.isSafeInteger(task.sent_bytes) || task.sent_bytes < 0 || task.sent_bytes > task.total_bytes ||
    (task.can_cancel && (task.direction !== "download" && task.direction !== "upload" ||
      !["queued", "admitted", "transferring", "verifying", "paused", "disconnected"].includes(task.state)))) {
    invalidResponse();
  }
}

function checkView(view: WorkspaceTransferTaskView, request: WorkspaceTransferTaskRequest): void {
  checkTask(view.task, request.workspace_id);
  if (view.workspace_id !== request.workspace_id || !sameTransferIdentity(view.task.identity, request.identity) ||
    (view.task.state === "completed" && view.receipt === null) ||
    (view.task.state === "cancelled" && view.receipt !== null) ||
    (view.receipt !== null && (view.receipt.size_bytes !== view.task.total_bytes || !/^[a-f0-9]{64}$/.test(view.receipt.sha256)))) {
    invalidResponse();
  }
}

export function createWorkspaceTransferRuntime(
  invokeCommand: CommandInvoker = invokeDesktopCommand,
): WorkspaceFileTransferRuntimePort {
  return Object.freeze({
    async queue(request: WorkspaceTransferQueueRequest) {
      const page = await invokeCommand<WorkspaceTransferQueueRequest, WorkspaceTransferQueuePage>(
        "workspace_transfer_queue", "workspace.transfer.queue", request,
      );
      if (page.workspace_id !== request.workspace_id || page.tasks.length > request.limit ||
        (page.next_sequence !== null && (!Number.isSafeInteger(page.next_sequence) || page.next_sequence <= request.after_sequence))) {
        invalidResponse();
      }
      let previous = request.after_sequence;
      for (const task of page.tasks) {
        checkTask(task, request.workspace_id);
        if (task.accepted_sequence <= previous || (page.next_sequence !== null && task.accepted_sequence > page.next_sequence)) {
          invalidResponse();
        }
        previous = task.accepted_sequence;
      }
      // A page filtered by current authority may be empty yet have a cursor.
      return page;
    },
    async query(request: WorkspaceTransferTaskRequest) {
      const view = await invokeCommand<WorkspaceTransferTaskRequest, WorkspaceTransferTaskView>(
        "workspace_transfer_query", "workspace.transfer.query", request,
      );
      checkView(view, request);
      return view;
    },
    async cancelDownload(request: WorkspaceTransferCancelDownloadRequest) {
      const view = await invokeCommand<WorkspaceTransferCancelDownloadRequest, WorkspaceTransferTaskView>(
        "workspace_transfer_cancel_download", "workspace.transfer.cancel_download", request,
      );
      checkView(view, request);
      if ((view.task.direction !== "download" && view.task.direction !== "upload") ||
        view.task.state !== "cancelled" || view.task.can_cancel || view.receipt !== null ||
        view.task.revision !== request.expected_revision + 1) invalidResponse();
      return view;
    },
    async upload(request: WorkspaceTransferUploadRequest) {
      const view = await invokeCommand<WorkspaceTransferUploadRequest, WorkspaceTransferTaskView>(
        "workspace_transfer_upload", "workspace.transfer.upload", request,
      );
      checkAdmission(view, request.workspace_id, request.operation_id, "upload");
      return view;
    },
    async download(request: WorkspaceTransferDownloadRequest) {
      const view = await invokeCommand<WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView>(
        "workspace_transfer_download", "workspace.transfer.download", request,
      );
      checkAdmission(view, request.workspace_id, request.operation_id, "download");
      return view;
    },
  });
}

function checkAdmission(view: WorkspaceTransferTaskView, workspaceId: string, operationId: string,
  direction: "upload" | "download"): void {
  checkView(view, { workspace_id: workspaceId, identity: view.task.identity });
  if (view.task.identity.idempotency_key !== operationId || view.task.direction !== direction) invalidResponse();
}

export const workspaceTransferRuntime = createWorkspaceTransferRuntime();
