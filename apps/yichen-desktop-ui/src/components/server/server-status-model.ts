import type {
  ServerControlListener,
  ServerControlSnapshot,
} from "../../platform/server-control-runtime.js";

export function mergeServerListenerCapacity(
  current: ServerControlSnapshot,
  next: ServerControlListener,
): ServerControlSnapshot {
  return {
    ...current,
    listener: {
      ...current.listener,
      connection_capacity: next.connection_capacity,
      active_connections: next.active_connections,
      rejected_connections: next.rejected_connections,
      worker_spawn_failures: next.worker_spawn_failures,
    },
  };
}

export function pendingApplicationCountLabel(
  count: number,
  includeUnit = true,
): string {
  return `${count >= 100 ? "至少 " : ""}${count}${includeUnit ? " 项" : ""}`;
}
