import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "./ipc-client.js";

export const projectUsageTokenFields = ["input_tokens", "output_tokens", "total_tokens", "cached_input_tokens", "reasoning_output_tokens"] as const;
const requestStates = ["reported", "unreported", "unknown"] as const;
const requestKinds = ["model", "compaction", "approval_review"] as const;
const requestFields = ["total", ...requestStates, ...requestKinds] as const;
const sourceFields = ["live", "retired", "incomplete"] as const;
type TokenField = (typeof projectUsageTokenFields)[number];

export type InteractiveProjectUsage = Readonly<{
  project_id: string;
  totals: Readonly<Record<TokenField, number | null>>;
  coverage: Readonly<Record<TokenField, number>>;
  requests: Readonly<Record<(typeof requestFields)[number], number>>;
  sources: Readonly<Record<(typeof sourceFields)[number], number>>;
  partial: boolean;
}>;
export type InteractiveBackup = Readonly<{
  backup_ref: string; relative_file: string; original_sha256: string; size_bytes: number; saved_at_unix_ms: number;
}>;
export type InteractiveBackupPage = Readonly<{ backups: readonly InteractiveBackup[]; next_before: string | null }>;
export type InteractiveBackupExport = Readonly<{ request_id: string }> & (
  | Readonly<{ status: "saved"; display_name: string; size_bytes: number }>
  | Readonly<{ status: "cancelled" | "rejected" }>
);
export type InteractiveInspectorRuntime = Readonly<{
  projectUsage: (projectId: string) => Promise<InteractiveProjectUsage>;
  listBackups: (scope: InteractiveConversationRef, before?: string) => Promise<InteractiveBackupPage>;
  exportBackup: (scope: InteractiveConversationRef, backupRef: string, requestId: string) => Promise<InteractiveBackupExport>;
}>;

const backupLimit = 20;
const backupBytes = 512 * 1024;
const isoLimit = 8_640_000_000_000_000;
const isCount = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const isDigest = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
function unconfirmed(): never { throw new DesktopRuntimeError("conversation.framework.inspector_response_unconfirmed", ""); }

function countRecord<K extends string>(value: unknown, fields: readonly K[]): Record<K, number> {
  if (!isRecord(value)) return unconfirmed();
  const result = {} as Record<K, number>;
  for (const field of fields) {
    const count = value[field];
    if (!isCount(count)) return unconfirmed();
    result[field] = count;
  }
  return result;
}

export function checkedProjectUsage(value: unknown, projectId: string): InteractiveProjectUsage {
  if (!isRecord(value) || value.project_id !== projectId || typeof value.partial !== "boolean" || !isRecord(value.totals)) return unconfirmed();
  const requests = countRecord(value.requests, requestFields);
  const coverage = countRecord(value.coverage, projectUsageTokenFields);
  const sources = countRecord(value.sources, sourceFields);
  if (requestStates.reduce((sum, field) => sum + requests[field], 0) !== requests.total ||
    requestKinds.reduce((sum, field) => sum + requests[field], 0) !== requests.total) return unconfirmed();
  const totals = {} as Record<TokenField, number | null>;
  for (const field of projectUsageTokenFields) {
    const count = value.totals[field];
    if (coverage[field] > requests.reported || (count !== null && (!isCount(count) || coverage[field] === 0))) return unconfirmed();
    // The host uses null for an unrepresentable total even when some requests reported it.
    totals[field] = count;
  }
  return { project_id: projectId, totals, coverage, requests, sources, partial: value.partial };
}

function isRelativeFile(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && [...value].length <= 4096 &&
    !/[:\\\u0000-\u001f\u007f-\u009f]/u.test(value) && value.split("/").every((part) => part !== "" && part !== "." && part !== "..");
}

function readBackup(value: unknown): InteractiveBackup {
  if (!isRecord(value) || !isDigest(value.backup_ref) || !isDigest(value.original_sha256) || !isRelativeFile(value.relative_file) ||
      !isCount(value.size_bytes) || value.size_bytes > backupBytes || !isCount(value.saved_at_unix_ms) || value.saved_at_unix_ms > isoLimit) return unconfirmed();
  const { backup_ref, original_sha256, relative_file, size_bytes, saved_at_unix_ms } = value;
  return { backup_ref, original_sha256, relative_file, size_bytes, saved_at_unix_ms };
}

export function checkedBackupPage(value: unknown, before?: string): InteractiveBackupPage {
  if (!isRecord(value) || !Array.isArray(value.backups) || value.backups.length > backupLimit ||
    (value.next_before !== null && (!isDigest(value.next_before) || (before !== undefined && value.next_before >= before)))) return unconfirmed();
  const backups = value.backups.map(readBackup);
  if (backups.some((backup, index) => {
    const upper = index === 0 ? before : backups[index - 1]?.backup_ref;
    return (upper !== undefined && backup.backup_ref >= upper) || (typeof value.next_before === "string" && backup.backup_ref < value.next_before);
  })) return unconfirmed();
  return { backups, next_before: value.next_before };
}

export function checkedBackupExport(value: unknown, requestId: string): InteractiveBackupExport {
  if (!isRecord(value) || value.request_id !== requestId) return unconfirmed();
  if (value.status === "cancelled" || value.status === "rejected") return { request_id: requestId, status: value.status };
  if (value.status !== "saved" || !isRelativeFile(value.display_name) || value.display_name.includes("/") ||
    [...value.display_name].length > 260 || !isCount(value.size_bytes) || value.size_bytes > backupBytes) return unconfirmed();
  return { request_id: requestId, status: "saved", display_name: value.display_name, size_bytes: value.size_bytes };
}

const knownBackupRejections = new Set([
  "engineering_backup_denied", "engineering_backup_unavailable", "engineering_backup_request_invalid",
  "engineering_backup_request_conflict", "engineering_backup_export_capacity",
].map((code) => "conversation.framework." + code));
export function backupExportUnconfirmed(cause: unknown): boolean {
  return !(cause instanceof DesktopRuntimeError) || !knownBackupRejections.has(cause.code);
}

type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;
export function createInteractiveInspectorRuntime(invoke: Invoke): InteractiveInspectorRuntime {
  return {
    async projectUsage(project_id) {
      return checkedProjectUsage(await invoke("conversation_framework_project_usage", "conversation.framework.project.usage", { project_id }), project_id);
    },
    async listBackups(scope, before) {
      return checkedBackupPage(await invoke("conversation_framework_engineering_backups_list", "conversation.framework.engineering.backups.list",
        { ...scope, limit: backupLimit, ...(before === undefined ? {} : { before }) }), before);
    },
    async exportBackup(scope, backup_ref, request_id) {
      return checkedBackupExport(await invoke("conversation_framework_engineering_backup_export", "conversation.framework.engineering.backup.export",
        { ...scope, backup_ref, request_id }), request_id);
    },
  };
}
