import { invoke } from "@tauri-apps/api/core";
import type { LocalFileEffectReceipt } from "../../../../.tmp/yichen-contracts/index.js";
import { checkedFileEffect } from "./local-files-actions-runtime.js";
import { DesktopRuntimeError } from "./ipc-client.js";

export type LocalFileRecycleEntry = Readonly<{
  recycle_id: string;
  operation_id: string;
  root_id: string;
  name: string;
  revision: string;
  kind: "file" | "directory";
  original_location: string;
  availability: "available" | "unavailable" | "unsupported_evidence";
}>;
export type LocalFileRecyclePage = Readonly<{ entries: readonly LocalFileRecycleEntry[]; next_cursor: string | null }>;
export type LocalFileRecyclePurgeReason = "not_empty" | "not_found" | "version_changed" | "read_only" | "denied" | "busy" | "unsupported" | "unavailable";
export type LocalFileRecyclePurgeOutcome =
  | Readonly<{ state: "completed"; removed: number; quarantined_metadata: number }>
  | Readonly<{ state: "partial"; removed: number; manifested: number; reason: LocalFileRecyclePurgeReason; remaining_revision: string }>
  | Readonly<{ state: "cancelled"; removed: number; manifested: number; remaining_revision: string }>
  | Readonly<{ state: "rejected"; reason: LocalFileRecyclePurgeReason }>
  | Readonly<{ state: "reconcile_required" }>;
export type LocalFileRecyclePurgeView = Readonly<{
  revision: string;
  receipt: Readonly<{ effect: LocalFileEffectReceipt;
    progress: Readonly<{ manifested: number; removed: number; inventory_complete: boolean }>;
    outcome: LocalFileRecyclePurgeOutcome | null; cancellation_requested: boolean }>;
}>;
export type LocalFileRecycleRequest = Readonly<{ operation_id: string; recycle_id: string; expected_revision: string }>;
export interface LocalFilesRecyclePort {
  readonly source: "native_owner";
  list(after: string | null, limit: number): Promise<LocalFileRecyclePage>;
  restoreOriginal(request: LocalFileRecycleRequest): Promise<LocalFileEffectReceipt>;
  restore(request: LocalFileRecycleRequest & Readonly<{ parent_ref: string; name: string }>): Promise<LocalFileEffectReceipt>;
  purge(request: LocalFileRecycleRequest): Promise<LocalFileRecyclePurgeView>;
  lookupEffect(operationId: string): Promise<LocalFileEffectReceipt | null>;
  lookupPurge(operationId: string): Promise<LocalFileRecyclePurgeView | null>;
  cancelPurge(operationId: string, expectedRevision: string): Promise<LocalFileRecyclePurgeView>;
}

type NativeInvoke = <T>(command: string, args: Record<string, unknown>) => Promise<T>;
const KEY = /^[a-f0-9]{64}$/;
const REASONS = ["not_empty", "not_found", "version_changed", "read_only", "denied", "busy", "unsupported", "unavailable"];
const count = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
function invalid(): never { throw new DesktopRuntimeError("local_files.response_binding_invalid", "local-files-recycle"); }

export function checkedRecyclePage(value: LocalFileRecyclePage, limit: number): LocalFileRecyclePage {
  if (value === null || typeof value !== "object" || !Array.isArray(value.entries) || value.entries.length > limit ||
    value.next_cursor !== null && !KEY.test(value.next_cursor)) invalid();
  const tokens = new Set<string>();
  for (const entry of value.entries) {
    if (entry === null || typeof entry !== "object" || !KEY.test(entry.recycle_id) || !KEY.test(entry.revision) ||
      typeof entry.operation_id !== "string" || !entry.operation_id || typeof entry.root_id !== "string" || !entry.root_id ||
      typeof entry.name !== "string" || !entry.name || typeof entry.original_location !== "string" || !entry.original_location ||
      !["file", "directory"].includes(entry.kind) || !["available", "unavailable", "unsupported_evidence"].includes(entry.availability) ||
      tokens.has(entry.recycle_id)) invalid();
    tokens.add(entry.recycle_id);
  }
  if (value.next_cursor !== null && value.next_cursor !== value.entries.at(-1)?.recycle_id) invalid();
  return value;
}

export function checkedRecyclePurge(value: LocalFileRecyclePurgeView, operationId: string): LocalFileRecyclePurgeView {
  if (value === null || typeof value !== "object" || !KEY.test(value.revision) || value.receipt === null || typeof value.receipt !== "object") invalid();
  const { effect, progress, outcome, cancellation_requested } = value.receipt;
  checkedFileEffect(effect, operationId);
  if (progress === null || typeof progress !== "object" || !count(progress.manifested) || !count(progress.removed) ||
    progress.removed > progress.manifested || typeof progress.inventory_complete !== "boolean" || typeof cancellation_requested !== "boolean") invalid();
  if (outcome === null) {
    if (!["prepared", "effect_started"].includes(effect.state)) invalid();
    return value;
  }
  if (typeof outcome !== "object") invalid();
  switch (outcome.state) {
    case "completed":
      if (effect.state !== "applied" || !progress.inventory_complete || outcome.removed !== progress.manifested ||
        outcome.removed !== progress.removed || !count(outcome.quarantined_metadata)) invalid();
      break;
    case "partial":
    case "cancelled":
      if ((effect.state !== "applied" && !(outcome.state === "cancelled" && effect.state === "rejected")) ||
        outcome.removed !== progress.removed || outcome.manifested !== progress.manifested || !KEY.test(outcome.remaining_revision) ||
        outcome.state === "partial" && (!progress.inventory_complete || !REASONS.includes(outcome.reason))) invalid();
      break;
    case "rejected":
      if (effect.state !== "rejected" || !REASONS.includes(outcome.reason)) invalid();
      break;
    case "reconcile_required":
      if (effect.state !== "reconcile_required") invalid();
      break;
    default: invalid();
  }
  return value;
}

// No remote port or renderer-supplied owner, host path, or private root is accepted.
export function createNativeLocalFilesRecycleRuntime(call: NativeInvoke = invoke): LocalFilesRecyclePort {
  return Object.freeze({ source: "native_owner" as const,
    async list(after: string | null, limit: number) {
      if (!Number.isSafeInteger(limit) || limit < 1 || limit > 64 || after !== null && !KEY.test(after)) invalid();
      return checkedRecyclePage(await call<LocalFileRecyclePage>("local_files_recycle_list", { after, limit }), limit);
    },
    async restoreOriginal(request: LocalFileRecycleRequest) {
      return checkedFileEffect(await call<LocalFileEffectReceipt>("local_files_recycle_restore_original", { request }), request.operation_id);
    },
    async restore(request: LocalFileRecycleRequest & Readonly<{ parent_ref: string; name: string }>) {
      return checkedFileEffect(await call<LocalFileEffectReceipt>("local_files_recycle_restore", { request }), request.operation_id);
    },
    async purge(request: LocalFileRecycleRequest) {
      return checkedRecyclePurge(await call<LocalFileRecyclePurgeView>("local_files_recycle_purge", { request }), request.operation_id);
    },
    async lookupEffect(operationId: string) {
      const result = await call<LocalFileEffectReceipt | null>("local_files_lookup_effect", { operationId });
      return result === null ? null : checkedFileEffect(result, operationId);
    },
    async lookupPurge(operationId: string) {
      const result = await call<LocalFileRecyclePurgeView | null>("local_files_recycle_purge_lookup", { operationId });
      return result === null ? null : checkedRecyclePurge(result, operationId);
    },
    async cancelPurge(operationId: string, expectedRevision: string) {
      return checkedRecyclePurge(await call<LocalFileRecyclePurgeView>("local_files_recycle_purge_cancel", { operationId, expectedRevision }), operationId);
    },
  });
}
