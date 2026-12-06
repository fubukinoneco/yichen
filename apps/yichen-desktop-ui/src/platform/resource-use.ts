import type {
  ResourceUseCancelResult, ResourceUseInstancePolicy, ResourceUseTarget, ResourceUseSnapshot,
  ResourceUseModuleOpenResult, ResourceUseModuleMediaOpenRequest, ResourceUseModuleMediaOpenResult,
  ModuleMediaSourceReleaseRequest, MediaSourceReleaseResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export interface ResourceUseRuntimePort {
  prepare(target: ResourceUseTarget, idempotencyKey: string, instancePolicy: ResourceUseInstancePolicy, requestedInstanceId: string | null): Promise<ResourceUseSnapshot>;
  commit(useId: string): Promise<ResourceUseSnapshot>;
  cancel(useId: string): Promise<ResourceUseCancelResult>;
  reportModuleOpen?(useId: string, ticketId: string, result: ResourceUseModuleOpenResult): Promise<ResourceUseSnapshot>;
  status?(useId: string): Promise<ResourceUseSnapshot>;
}

export interface ResourceUseModuleAcceptance {
  accept(result: ResourceUseModuleOpenResult): Promise<ResourceUseSnapshot>;
}

export class ResourceUseAcceptanceUnknownError extends Error {
  readonly resourceUseAcceptance = "unknown";
  constructor(readonly useId: string, readonly cause: unknown) {
    super("resource.use_module_acceptance_unknown");
  }
}

export function isResourceUseAcceptanceUnknown(error: unknown): boolean {
  return error instanceof ResourceUseAcceptanceUnknownError;
}

export function sameModuleOpenResult(left: ResourceUseModuleOpenResult | null, right: ResourceUseModuleOpenResult): boolean {
  if (left?.status !== right.status) return false;
  if (left.status === "failed" && right.status === "failed") return left.error_code === right.error_code;
  return left.status === "opened" && right.status === "opened" && left.instance_id === right.instance_id &&
    left.session_id === right.session_id && left.reference_ownership === right.reference_ownership &&
    left.capabilities.length === right.capabilities.length && left.capabilities.every((value, index) => value === right.capabilities[index]);
}

/** Recover one lost acknowledgement without replaying a different business result. */
export async function confirmResourceUseModuleOpen(
  runtime: ResourceUseRuntimePort,
  ticket: import("../../../../.tmp/yichen-contracts/index.js").ResourceUseModuleOpenTicket,
  result: ResourceUseModuleOpenResult,
  options: { timeoutMs?: number } = {},
): Promise<ResourceUseSnapshot> {
  if (!runtime.reportModuleOpen) throw new Error("resource.use_module_projection_unavailable");
  const confirmed = (snapshot: ResourceUseSnapshot) => snapshot.use_id === ticket.use_id &&
    snapshot.module_open_ticket?.ticket_id === ticket.ticket_id && snapshot.phase === "completed" &&
    sameModuleOpenResult(snapshot.module_open_result, result);
  const budget = options.timeoutMs ?? 30_000;
  if (!Number.isSafeInteger(budget) || budget < 1 || budget > 30_000) throw new Error("resource.use_invalid_acceptance_timeout");
  const deadline = Date.now() + budget;
  const bounded = async <T>(work: () => Promise<T>, fraction = 1): Promise<T> => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([work(), new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("resource.use_module_acceptance_timeout")), Math.max(1, Math.floor((deadline - Date.now()) * fraction)));
      })]);
    } finally { if (timer !== undefined) clearTimeout(timer); }
  };
  let snapshot: ResourceUseSnapshot;
  try { snapshot = await bounded(() => runtime.reportModuleOpen!(ticket.use_id, ticket.ticket_id, result), 0.5); }
  catch (cause) {
    let status: ResourceUseSnapshot;
    try {
      if (!runtime.status) throw cause;
      status = await bounded(() => runtime.status!(ticket.use_id), 0.5);
    } catch { throw new ResourceUseAcceptanceUnknownError(ticket.use_id, cause); }
    if (confirmed(status)) return status;
    if (status.use_id !== ticket.use_id || status.module_open_ticket?.ticket_id !== ticket.ticket_id) {
      throw new ResourceUseAcceptanceUnknownError(ticket.use_id, cause);
    }
    if (status.phase !== "opening") {
      if (status.phase === "failed" || status.phase === "cancelled") throw new Error("resource.use_module_open_rejected");
      throw new ResourceUseAcceptanceUnknownError(ticket.use_id, cause);
    }
    try { snapshot = await bounded(() => runtime.reportModuleOpen!(ticket.use_id, ticket.ticket_id, result)); }
    catch (retryCause) {
      const code = retryCause !== null && typeof retryCause === "object" && "code" in retryCause ? retryCause.code : null;
      if (code === "resource.use_module_source_unconfirmed" || code === "resource.use_module_source_mismatch" || code === "resource.use_request_invalid") throw retryCause;
      throw new ResourceUseAcceptanceUnknownError(ticket.use_id, retryCause);
    }
  }
  if (confirmed(snapshot)) return snapshot;
  if (snapshot.phase === "failed" || snapshot.phase === "cancelled") throw new Error("resource.use_module_open_rejected");
  throw new ResourceUseAcceptanceUnknownError(ticket.use_id, new Error("resource.use_module_open_unconfirmed"));
}

export const desktopResourceUseRuntime: ResourceUseRuntimePort = {
  prepare: (target, idempotency_key, instance_policy, requested_instance_id) => invokeDesktopCommand(
    "resource_manager_use_prepare", "resource.manager_use_prepare", { target, idempotency_key, instance_policy, requested_instance_id }),
  commit: use_id => invokeDesktopCommand("resource_manager_use_commit", "resource.manager_use_commit", { use_id }),
  cancel: use_id => invokeDesktopCommand("resource_manager_use_cancel", "resource.manager_use_cancel", { use_id }),
  status: use_id => invokeDesktopCommand("resource_manager_use_status", "resource.manager_use_status", { use_id }),
  reportModuleOpen: (use_id, ticket_id, result) => invokeDesktopCommand(
    "resource_manager_use_module_open_result", "resource.manager_use_module_open_result", { use_id, ticket_id, result }),
};

export const desktopResourceMediaRuntime = {
  open: (request: ResourceUseModuleMediaOpenRequest): Promise<ResourceUseModuleMediaOpenResult> => invokeDesktopCommand(
    "resource_manager_use_module_media_open", "resource.manager_use_module_media_open", request),
  release: (request: ModuleMediaSourceReleaseRequest): Promise<MediaSourceReleaseResult> => invokeDesktopCommand(
    "resource_manager_use_module_media_release", "resource.manager_use_module_media_release", request),
};
