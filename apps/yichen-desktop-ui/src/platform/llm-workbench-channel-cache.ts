import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type WorkbenchChannelCacheStatus = Readonly<{
  status: "ready" | "recovering" | "unavailable";
  catalog_revision: number | null;
  catalog_sha256: string | null;
  search_revision: number | null;
  refreshed_at_unix_ms: number | null;
  stale: boolean;
}>;
export type WorkbenchChannelCacheRuntime = Readonly<{
  status: () => Promise<WorkbenchChannelCacheStatus>;
  refresh: () => Promise<WorkbenchChannelCacheStatus>;
}>;
type Invoke = (name: string, operation: string, payload: Record<string, never>) => Promise<unknown>;

function revision(value: unknown): value is number | null {
  return value === null || (typeof value === "number" && Number.isSafeInteger(value) && value >= 0);
}

function checkedStatus(value: unknown): WorkbenchChannelCacheStatus {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new DesktopRuntimeError("llm.workbench.channels.response_unconfirmed", "");
  const { status, catalog_revision, catalog_sha256, search_revision, refreshed_at_unix_ms, stale } = value as Record<string, unknown>;
  if ((status !== "ready" && status !== "recovering" && status !== "unavailable") || !revision(catalog_revision) ||
    !revision(search_revision) || !revision(refreshed_at_unix_ms) || typeof stale !== "boolean" ||
    (catalog_sha256 !== null && (typeof catalog_sha256 !== "string" || !/^[0-9a-f]{64}$/u.test(catalog_sha256))) ||
    (refreshed_at_unix_ms !== null && refreshed_at_unix_ms > 8_640_000_000_000_000)) {
    throw new DesktopRuntimeError("llm.workbench.channels.response_unconfirmed", "");
  }
  return { status, catalog_revision, catalog_sha256, search_revision, refreshed_at_unix_ms, stale };
}

export function createWorkbenchChannelCacheRuntime(invoke: Invoke): WorkbenchChannelCacheRuntime {
  async function read(verb: "status" | "refresh") {
    return checkedStatus(await invoke(`llm_workbench_channel_cache_${verb}`, `llm.management.channel_cache.${verb}`, {}));
  }
  return { status: () => read("status"), refresh: () => read("refresh") };
}

export const workbenchChannelCacheRuntime = createWorkbenchChannelCacheRuntime(invokeDesktopCommand);
