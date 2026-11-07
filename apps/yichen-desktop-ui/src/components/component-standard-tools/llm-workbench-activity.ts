import type {
  ComponentWorkbenchTaskLifecycleState,
  ComponentWorkbenchTaskPhase,
  ComponentWorkbenchTaskSummary,
} from "../../platform/component-llm-workbench-runtime.js";

export type LlmWorkbenchTaskActivity = Readonly<{
  state: ComponentWorkbenchTaskLifecycleState;
  phase: ComponentWorkbenchTaskPhase | null;
  execution_ref: string;
  terminal_disposition: ComponentWorkbenchTaskSummary["terminal_disposition"];
}>;

export function projectLlmWorkbenchTaskActivity(
  task: ComponentWorkbenchTaskSummary,
): LlmWorkbenchTaskActivity {
  return {
    state: task.lifecycle_state,
    phase: task.phase,
    execution_ref: task.execution_ref,
    terminal_disposition: task.terminal_disposition,
  };
}
