import { invokeDesktopCommand } from "./ipc-client.js";

export type DependencyArtifact = Readonly<{
  id: string; kind: string; required_for_core: boolean; startup_required?: boolean;
  state: string; reason_code: string; declared_version: string | null;
  observed_version: string | null; packaging_preference: string;
}>;
export type DependencyCache = Readonly<{
  mode?: never;
  schema_version: number; current_build_id: string; current_catalog_sha256: string | null;
  stale: boolean;
  last_success: Readonly<{
    checked_at_ms: number; build_id: string; catalog_sha256: string; scope: string;
    report: Readonly<{ core_ready: boolean; artifacts: readonly DependencyArtifact[] }>;
    managed: readonly Readonly<{ family: string; state: string; active_env_id: string | null; pending_env_id: string | null; blockers: readonly string[] }>[];
  }> | null;
  last_error: Readonly<{ attempted_at_ms: number; code: string }> | null;
}>;
export type UnsealedDependencyView = Readonly<{
  mode: "unsealed";
  last_check: Readonly<{ checked_at_ms: number; artifacts: readonly Readonly<{
    id: string; state: "present_unverified" | "missing" | "unknown";
  }>[] }> | null;
}>;
export type DependencyView = DependencyCache | UnsealedDependencyView;
export type DependencyJob = Readonly<{
  phase: "running" | "succeeded" | "failed";
  output: string;
  output_truncated: boolean;
  output_incomplete: boolean;
  exit_code: number | null;
  code: string | null;
}>;

export const readDependencyCache = (): Promise<DependencyView> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "cache" });

// Keep an explicitly requested check single-flight even when the view is remounted.
const checks = new Map<string, Promise<DependencyView>>();
export const pendingDependencyCheck = (scope: string) => checks.get(scope);
export function checkDependencies(scope: string): Promise<DependencyView> {
  const pending = checks.get(scope);
  if (pending) return pending;
  const operation: Promise<DependencyView> = invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "check" });
  checks.set(scope, operation);
  void operation.finally(() => { if (checks.get(scope) === operation) checks.delete(scope); }).catch(() => {});
  return operation;
}
export const startDependencyUpdate = (): Promise<DependencyJob> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "start" });

export const readDependencyJob = (): Promise<DependencyJob | null> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "job" });

type OptionalModel = Readonly<{ state: "missing" | "installed" | "conflict" }>;
export const readHiyoriDependency = (): Promise<OptionalModel> =>
  invokeDesktopCommand("desktop_dependencies", "desktop.dependencies", { operation: "hiyori_status" });
const modelInstalls = new Map<string, Promise<OptionalModel>>();
export const pendingHiyoriInstall = (person: string) => modelInstalls.get(person);
export function installHiyoriDependency(person: string, termsAccepted: boolean): Promise<OptionalModel> {
  if (!termsAccepted) return Promise.reject(new Error("maintenance.models.terms_required"));
  const pending = modelInstalls.get(person);
  if (pending) return pending;
  const result: Promise<OptionalModel> = invokeDesktopCommand("desktop_dependencies", "desktop.dependencies",
    { operation: "install_hiyori", terms_accepted: termsAccepted });
  modelInstalls.set(person, result);
  void result.finally(() => modelInstalls.delete(person)).catch(() => {});
  return result;
}
