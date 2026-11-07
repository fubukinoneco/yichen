import { invokeDesktopCommand } from "./ipc-client.js";

export type DependencyArtifact = Readonly<{
  id: string; kind: string; required_for_core: boolean; startup_required?: boolean;
  state: string; reason_code: string; declared_version: string | null;
  observed_version: string | null; packaging_preference: string;
}>;
export type DependencyCache = Readonly<{
  schema_version: number; current_build_id: string; current_catalog_sha256: string | null;
  stale: boolean;
  last_success: Readonly<{
    checked_at_ms: number; build_id: string; catalog_sha256: string; scope: string;
    report: Readonly<{ core_ready: boolean; artifacts: readonly DependencyArtifact[] }>;
    managed: readonly Readonly<{ family: string; state: string; active_env_id: string | null; pending_env_id: string | null; blockers: readonly string[] }>[];
  }> | null;
  last_error: Readonly<{ attempted_at_ms: number; code: string }> | null;
}>;
export type DependencyFamily = "cpu" | "shared-gpu";
export type DependencyLaunch = Readonly<{
  started: boolean; restart_required: boolean; installation_complete: boolean;
}>;

export const readDependencyCache = (): Promise<DependencyCache> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "cache" });

// Keep an explicitly requested check single-flight even when the view is remounted.
const checks = new Map<string, Promise<DependencyCache>>();
export const pendingDependencyCheck = (scope: string) => checks.get(scope);
export function checkDependencies(scope: string): Promise<DependencyCache> {
  const pending = checks.get(scope);
  if (pending) return pending;
  const operation: Promise<DependencyCache> = invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "check" });
  checks.set(scope, operation);
  void operation.finally(() => { if (checks.get(scope) === operation) checks.delete(scope); }).catch(() => {});
  return operation;
}
export const launchDependencyUpdate = (family: DependencyFamily): Promise<DependencyLaunch> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "launch", family });
