import type { WorkspaceRemoteCapabilityInvokeResult } from "../../../../.tmp/yichen-contracts/index.js";

/** The native broker validates the owner DTO; this also prevents JS from rounding native cursors. */
export function nativeResultField<T>(result: WorkspaceRemoteCapabilityInvokeResult, content: string, action: string, name: string): T {
  if (result.content_id !== content || result.action !== action || !result.data || typeof result.data !== "object"
    || Array.isArray(result.data) || !(name in result.data)) throw "remote.capability_response_invalid";
  const value = (result.data as Record<string, unknown>)[name];
  function safeNumbers(value: unknown): boolean {
    if (typeof value === "number") return Number.isSafeInteger(value) && value >= 0;
    if (Array.isArray(value)) return value.every(safeNumbers);
    if (value && typeof value === "object") return Object.values(value).every(safeNumbers);
    return true;
  }
  if (!value || !safeNumbers(value)) throw "remote.capability_response_invalid";
  return value as T;
}
