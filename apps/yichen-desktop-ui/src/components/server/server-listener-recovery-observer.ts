import type {
  ServerControlRuntimePort,
  ServerControlSnapshot,
} from "../../platform/server-control-runtime.js";

type ServerListenerRecoveryRuntime = Pick<
  ServerControlRuntimePort,
  "snapshot" | "subscribeListenerRecoveryChanged"
>;

export type ServerListenerRecoverySnapshotSource = "initial" | "event";

export type ServerListenerRecoveryObserverCallbacks = Readonly<{
  onSnapshot: (
    snapshot: ServerControlSnapshot,
    source: ServerListenerRecoverySnapshotSource,
  ) => void;
  onSnapshotError: (
    cause: unknown,
    source: ServerListenerRecoverySnapshotSource,
  ) => void;
  onSubscriptionError: (cause: unknown) => void;
}>;

export function observeServerListenerRecovery(
  runtime: ServerListenerRecoveryRuntime,
  callbacks: ServerListenerRecoveryObserverCallbacks,
  readInitialSnapshot = true,
): () => void {
  let active = true;
  let initialRequestStarted = false;
  let snapshotInFlight = false;
  let refreshQueued = false;
  let stopListening: (() => void) | null = null;

  const readSnapshot = async (
    source: ServerListenerRecoverySnapshotSource,
  ): Promise<void> => {
    if (!active) return;
    if (snapshotInFlight) {
      refreshQueued = true;
      return;
    }
    snapshotInFlight = true;
    try {
      const snapshot = await runtime.snapshot();
      if (active) callbacks.onSnapshot(snapshot, source);
    } catch (cause: unknown) {
      if (active) callbacks.onSnapshotError(cause, source);
    } finally {
      snapshotInFlight = false;
      if (active && refreshQueued) {
        refreshQueued = false;
        void readSnapshot("event");
      }
    }
  };

  const handleRecoveryChanged = () => {
    if (!active) return;
    if (!initialRequestStarted || snapshotInFlight) {
      refreshQueued = true;
      return;
    }
    void readSnapshot("event");
  };

  void (async () => {
    try {
      const stop = await runtime.subscribeListenerRecoveryChanged(
        handleRecoveryChanged,
      );
      if (!active) {
        stop();
        return;
      }
      stopListening = stop;
    } catch (cause: unknown) {
      if (!active) return;
      callbacks.onSubscriptionError(cause);
    }

    if (!active) return;
    initialRequestStarted = true;
    if (readInitialSnapshot) {
      // A notification received before this point is already covered by this read.
      refreshQueued = false;
      void readSnapshot("initial");
    } else if (refreshQueued) {
      refreshQueued = false;
      void readSnapshot("event");
    }
  })();

  return () => {
    active = false;
    refreshQueued = false;
    const stop = stopListening;
    stopListening = null;
    stop?.();
  };
}
