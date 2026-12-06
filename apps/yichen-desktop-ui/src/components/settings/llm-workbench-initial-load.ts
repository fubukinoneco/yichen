import { DesktopRuntimeError } from "../../platform/ipc-client.js";

export type LlmWorkbenchInitialLoadPhase =
  | "loading"
  | "initializing"
  | "paused"
  | "pending";

// This limits UI observation, not the lifetime of the backend initialization.
const OBSERVATION_BUDGET_MS = 60_000;

export function observeLlmWorkbenchInitialLoad<T>(
  port: Readonly<{
    load: () => Promise<T>;
    phase: (phase: LlmWorkbenchInitialLoadPhase) => void;
    ready: (snapshot: T) => void;
    failed: (error: unknown) => void;
    retryRuntimeUnavailable?: boolean;
  }>,
): () => void {
  let active = true;
  let inFlight = false;
  let expired = false;
  let retryDelayMs = 1_000;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  const budgetTimer = setTimeout(() => {
    if (!active) return;
    expired = true;
    if (retryTimer !== undefined) clearTimeout(retryTimer);
    port.phase(inFlight ? "pending" : "paused");
  }, OBSERVATION_BUDGET_MS);

  const finish = () => {
    active = false;
    clearTimeout(budgetTimer);
    if (retryTimer !== undefined) clearTimeout(retryTimer);
  };
  const load = async () => {
    if (!active || expired) return;
    inFlight = true;
    try {
      const snapshot = await port.load();
      if (!active) return;
      finish();
      port.ready(snapshot);
    } catch (error: unknown) {
      if (!active) return;
      if (
        !(error instanceof DesktopRuntimeError) ||
        (error.code !== "llm.workbench.not_ready" &&
          !(port.retryRuntimeUnavailable && error.code === "llm.workbench.runtime_unavailable"))
      ) {
        finish();
        port.failed(error);
        return;
      }
      if (expired) {
        port.phase("paused");
        return;
      }
      port.phase("initializing");
      retryTimer = setTimeout(() => void load(), retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, 5_000);
    } finally {
      inFlight = false;
    }
  };

  port.phase("loading");
  void load();
  return finish;
}
