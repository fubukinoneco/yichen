import type { WorkspacePageDeclaration } from "../../../../.tmp/yichen-contracts/index.js";

export type LocalServerPageAuthorityState = Readonly<{
  phase: "idle" | "loading" | "ready" | "failed";
  authority: "unknown" | "absent" | "hosted";
  page: WorkspacePageDeclaration | null;
  stale: boolean;
}>;

export function createLocalServerPageAuthorityState(
  phase: "idle" | "loading" = "idle",
): LocalServerPageAuthorityState {
  return { phase, authority: "unknown", page: null, stale: false };
}

export function beginLocalServerPageRead(
  current: LocalServerPageAuthorityState,
): LocalServerPageAuthorityState {
  if (current.authority === "hosted") return current;
  return { ...current, phase: "loading", stale: false };
}

export function acceptLocalServerPage(
  current: LocalServerPageAuthorityState,
  page: WorkspacePageDeclaration | null,
): LocalServerPageAuthorityState {
  if (page !== null) {
    return { phase: "ready", authority: "hosted", page, stale: false };
  }
  if (current.authority === "hosted" && current.page !== null) {
    return { ...current, phase: "failed", stale: true };
  }
  return { phase: "ready", authority: "absent", page: null, stale: false };
}

export function failLocalServerPageRead(
  current: LocalServerPageAuthorityState,
): LocalServerPageAuthorityState {
  return {
    ...current,
    phase: "failed",
    stale: current.authority === "hosted",
  };
}
