import type { FrameworkRun } from "../../src/platform/framework-conversation-runtime.js";

export function frameworkRun(
  overrides: Partial<FrameworkRun> = {},
): FrameworkRun {
  return {
    run_id: "run-1",
    request_id: "request-1",
    status: "running",
    phase: "calling_model",
    revision: 1,
    terminal: false,
    run_handle: "opaque-scope-handle",
    interaction: null,
    progress: null,
    error_code: null,
    delivery_status: "pending",
    ...overrides,
  };
}
