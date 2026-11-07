import { invoke } from "@tauri-apps/api/core";
import type {
  LocalFileDirectoryBindingReceipt,
  LocalFileDirectoryBindingRequest,
  LocalFileEffectReceipt,
  LocalFileMutationRequest,
  LocalFileMutationSubmission,
  TransferTaskStatus,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "./ipc-client.js";
import type { WorkspaceResourceRuntimePort } from "./workspace-resource-runtime.js";

export interface LocalFilesActionsPort {
  readonly source: "native_owner" | "remote";
  mutate(request: LocalFileMutationRequest): Promise<LocalFileMutationSubmission>;
  lookup(operationId: string): Promise<LocalFileEffectReceipt | null>;
  lookupAccepted?(operationId: string): Promise<TransferTaskStatus | null>;
}

export interface LocalFilesScopedActionsPort extends LocalFilesActionsPort {
  readonly contextKey: string;
}

export interface LocalFilesDirectoryBindingPort {
  bindDirectory(request: LocalFileDirectoryBindingRequest): Promise<LocalFileDirectoryBindingReceipt>;
  lookupDirectoryBinding(operationId: string): Promise<LocalFileDirectoryBindingReceipt | null>;
}

type NativeInvoke = <T>(command: string, arguments_: Record<string, unknown>) => Promise<T>;
const REFERENCE = /^[a-f0-9]{64}$/;
const DIRECTORY_ANCHOR = /^loc:[a-f0-9]{64}:[0-7][a-f0-9]{15}$/;
const STATES = ["prepared", "effect_started", "backup_moved", "applied", "partial", "restored", "rejected", "reconcile_required"];
const FAILURES = ["invalid_request", "not_found", "stale_reference", "conflict", "denied", "unavailable", "limit_exceeded"];
const TRANSFER_STATES = ["queued", "admitted", "transferring", "verifying", "committing", "completed", "paused",
  "disconnected", "failed", "cancelled", "revoked", "effect_uncertain"];

function transferIdentifier(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 128 && !/[^\x00-\x7f]|\s/.test(value);
}

function invalid(): never {
  throw new DesktopRuntimeError("local_files.response_binding_invalid", "local-files-actions");
}

export function checkedFileEffect(value: LocalFileEffectReceipt, operationId: string): LocalFileEffectReceipt {
  if (value === null || typeof value !== "object" || value.operation_id !== operationId || !STATES.includes(value.state) ||
    (value.accepted_sequence !== null && (!Number.isSafeInteger(value.accepted_sequence) || value.accepted_sequence <= 0)) ||
    (value.failure !== null && !FAILURES.includes(value.failure)) ||
    ((value.state === "rejected" || value.state === "restored" || value.state === "partial") && value.failure === null)) invalid();
  if (value.entry !== null && (!REFERENCE.test(value.entry.entry_ref) || !value.entry.revision ||
    !value.entry.display_name || !["file", "directory"].includes(value.entry.kind))) invalid();
  return value;
}

export function checkedMoveAcceptance(task: TransferTaskStatus, operationId: string, sourceId?: string): TransferTaskStatus {
  if (task === null || typeof task !== "object" || task.identity === null || typeof task.identity !== "object" ||
    task.identity.idempotency_key !== operationId ||
    task.identity.protocol_version !== 1 || !transferIdentifier(task.identity.source_id) || !transferIdentifier(task.identity.transfer_id) ||
    (sourceId !== undefined && task.identity.source_id !== sourceId) || task.direction !== "local_copy" || task.category !== "file" ||
    !TRANSFER_STATES.includes(task.state) || task.owner !== null || task.can_cancel !== false ||
    !Number.isSafeInteger(task.accepted_sequence) || task.accepted_sequence <= 0 ||
    !Number.isSafeInteger(task.revision) || task.revision <= 0 || !Number.isSafeInteger(task.total_bytes) || task.total_bytes < 0 ||
    !Number.isSafeInteger(task.verified_bytes) || task.verified_bytes < 0 || task.verified_bytes > task.total_bytes ||
    !Number.isSafeInteger(task.sent_bytes) || task.sent_bytes < 0 || task.sent_bytes > task.total_bytes) invalid();
  return task;
}

export function checkedFileSubmission(value: LocalFileMutationSubmission, operationId: string,
  sourceId?: string): LocalFileMutationSubmission {
  checkedFileEffect(value, operationId);
  if (value.accepted_transfer !== undefined && value.accepted_transfer !== null) {
    checkedMoveAcceptance(value.accepted_transfer, operationId, sourceId);
  }
  return value;
}

function checkedBinding(value: LocalFileDirectoryBindingReceipt, operationId: string): LocalFileDirectoryBindingReceipt {
  checkedFileEffect(value.effect, operationId);
  if (!["pending", "confirmed", "retired"].includes(value.catalog_state)) invalid();
  if (value.catalog_state === "confirmed" && value.target === null) invalid();
  if (value.target !== null && (value.catalog_state !== "confirmed" || value.effect.state !== "applied" ||
    !value.target.root_id || !DIRECTORY_ANCHOR.test(value.target.directory_anchor) ||
    value.target.directory_anchor.endsWith(":0000000000000000") || !value.target.display_name ||
    !Number.isSafeInteger(value.target.root_security_generation) || value.target.root_security_generation <= 0 ||
    !Number.isSafeInteger(value.target.definition_version) || value.target.definition_version <= 0)) invalid();
  return value;
}

// These commands resolve the native owner themselves. A remote workspace must
// supply its own controlled adapter, never use this one as a fallback.
export function createNativeLocalFilesActionsRuntime(call: NativeInvoke = invoke): LocalFilesActionsPort & LocalFilesDirectoryBindingPort {
  return Object.freeze({
    source: "native_owner" as const,
    async mutate(request: LocalFileMutationRequest) {
      return checkedFileSubmission(await call<LocalFileMutationSubmission>("local_files_mutate", { request }), request.operation_id);
    },
    async lookup(operationId: string) {
      const result = await call<LocalFileEffectReceipt | null>("local_files_lookup_effect", { operationId });
      return result === null ? null : checkedFileEffect(result, operationId);
    },
    async lookupAccepted(operationId: string) {
      const result = await call<TransferTaskStatus | null>("local_files_lookup_move_acceptance", { operationId });
      if (result === null) return null;
      return checkedMoveAcceptance(result, operationId);
    },
    async bindDirectory(request: LocalFileDirectoryBindingRequest) {
      return checkedBinding(await call<LocalFileDirectoryBindingReceipt>("local_files_register_directory_binding", { request }), request.operation_id);
    },
    async lookupDirectoryBinding(operationId: string) {
      const result = await call<LocalFileDirectoryBindingReceipt | null>("local_files_lookup_directory_binding", { operationId });
      return result === null ? null : checkedBinding(result, operationId);
    },
  });
}

// The scope is the native-verified service/member/device receipt correlation,
// not a renderer identity. Every call keeps it fixed, including later recovery.
export function createRemoteLocalFilesActionsRuntime(workspaceId: string, receiptScope: string,
  resource: WorkspaceResourceRuntimePort): LocalFilesScopedActionsPort {
  if (!REFERENCE.test(receiptScope)) invalid();
  const contentId = "server.local_files";
  async function request(operation: "local_files.mutate" | "local_files.lookup_effect", operationId: string,
    mutation?: LocalFileMutationRequest["mutation"]): Promise<LocalFileMutationSubmission | null> {
    if (!/^[a-f0-9]{32}$/.test(operationId)) throw new DesktopRuntimeError("local_files.invalid_request", "local-files-actions");
    const result = await resource.invoke({ workspace_id: workspaceId, content_id: contentId, operation,
      effect: operation === "local_files.mutate" ? "mutation" : "read_only",
      idempotency_key: operation === "local_files.mutate" ? operationId : null,
      arguments: mutation === undefined ? { operation_id: operationId, receipt_scope: receiptScope }
        : { operation_id: operationId, mutation, receipt_scope: receiptScope } });
    if (result.content_id !== contentId || result.operation !== operation) invalid();
    if (result.data === null && operation === "local_files.lookup_effect") return null;
    const receipt = operation === "local_files.mutate"
      ? checkedFileSubmission(result.data as LocalFileMutationSubmission, operationId, workspaceId)
      : checkedFileEffect(result.data as LocalFileEffectReceipt, operationId);
    if (receipt.entry !== null || receipt.recycle_id !== null) invalid();
    return receipt;
  }
  return Object.freeze({ source: "remote" as const, contextKey: JSON.stringify(["remote", receiptScope]),
    async mutate(value: LocalFileMutationRequest) {
      const result = await request("local_files.mutate", value.operation_id, value.mutation);
      if (result === null) invalid();
      return result;
    },
    lookup: (operationId: string) => request("local_files.lookup_effect", operationId),
    async lookupAccepted(operationId: string) {
      if (!/^[a-f0-9]{32}$/.test(operationId)) invalid();
      const operation = "local_files.lookup_move_acceptance";
      const result = await resource.invoke({ workspace_id: workspaceId, content_id: contentId, operation,
        effect: "read_only", idempotency_key: null, arguments: { operation_id: operationId, receipt_scope: receiptScope } });
      if (result.content_id !== contentId || result.operation !== operation) invalid();
      if (result.data === null) return null;
      const task = result.data as TransferTaskStatus;
      return checkedMoveAcceptance(task, operationId, workspaceId);
    },
  });
}
