/** Single-flight reads of the existing terminal inbox; never resubmits a turn. */
export function startBeichenTerminalCatchUp(port: Readonly<{
  isCurrent: () => boolean;
  read: (isCurrent: () => boolean) => Promise<void>;
}>): Readonly<{ wake: () => void; dispose: () => void }> {
  let disposed = false;
  let running = false;
  let pending = false;
  const isCurrent = () => !disposed && port.isCurrent();
  const drain = async () => {
    if (running) return;
    running = true;
    try {
      while (pending && isCurrent()) {
        pending = false;
        try {
          await port.read(isCurrent);
        } catch {
          // Other work may complete while the renderer is away or the inbox is busy.
          // The next foreground/native hint can read the same durable receipts.
        }
      }
    } finally {
      running = false;
    }
  };
  const wake = () => {
    if (!isCurrent()) return;
    pending = true;
    void drain();
  };
  wake();
  return {
    wake,
    dispose: () => {
      disposed = true;
      pending = false;
    },
  };
}

export function listenForDesktopForeground(
  focusSource: EventTarget,
  visibilitySource: EventTarget & Pick<Document, "visibilityState">,
  wake: () => void,
): () => void {
  const onForeground = () => {
    if (visibilitySource.visibilityState === "visible") wake();
  };
  focusSource.addEventListener("focus", onForeground);
  visibilitySource.addEventListener("visibilitychange", onForeground);
  return () => {
    focusSource.removeEventListener("focus", onForeground);
    visibilitySource.removeEventListener("visibilitychange", onForeground);
  };
}

type TerminalDeliveryAckResult = Readonly<{ acknowledged: boolean }>;

export function createTerminalDeliveryAcknowledger<Scope extends object>(
  send: (deliveryId: string) => Promise<TerminalDeliveryAckResult>,
) {
  const byScope = new WeakMap<Scope, Map<string, Promise<TerminalDeliveryAckResult | null>>>();
  return (
    scope: Scope,
    deliveryId: string,
    isCurrent: () => boolean,
  ): Promise<TerminalDeliveryAckResult | null> => {
    if (!isCurrent()) return Promise.resolve(null);
    let flights = byScope.get(scope);
    if (flights === undefined) {
      flights = new Map();
      byScope.set(scope, flights);
    }
    const existing = flights.get(deliveryId);
    if (existing !== undefined) return existing;
    const ownFlights = flights;
    const flight = Promise.resolve().then(async () => {
      if (!isCurrent()) return null;
      return send(deliveryId);
    }).finally(() => ownFlights.delete(deliveryId));
    ownFlights.set(deliveryId, flight);
    return flight;
  };
}
