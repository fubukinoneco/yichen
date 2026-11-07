import type { SystemActivitySnapshot } from "../../../.tmp/yichen-contracts/index.js";

export function idleSystemActivity(): SystemActivitySnapshot {
  return {
    observed_at_unix_ms: 100,
    beichen_running: true,
    beichen_active_requests: 0,
    beichen_pending_requests: 0,
    workbench_running: true,
    workbench_tasks: {
      queued: 0,
      active: 0,
      waiting: 0,
      cancelling: 0,
      finalizing: 0,
    },
    workbench_tasks_has_more: false,
    errors: [],
  };
}
