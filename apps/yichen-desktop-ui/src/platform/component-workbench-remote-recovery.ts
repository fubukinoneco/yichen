import type {
  ComponentWorkbenchDisplaySnapshot,
  ComponentWorkbenchPortError,
  ComponentWorkbenchTaskListResponse,
} from "./component-llm-workbench-runtime.js";

// Passive admission facts are not TaskSummary rows or execution authority.
export type ComponentWorkbenchAdmissionStatus = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.admission-status.result";
  caller_idempotency_key: string;
  task_port_ref: string;
  execution_ref: string;
  state: "not_found" | "current" | "historical" | "unavailable" | "unknown";
  worker_submitted: boolean | null;
  dispatch_phase: "not_attempted" | "attempted" | "submitted" | "unknown";
  error: ComponentWorkbenchPortError | null;
}>;

export type ComponentWorkbenchRemoteAdmissionSummary =
  ComponentWorkbenchAdmissionStatus &
    Readonly<{ display: ComponentWorkbenchDisplaySnapshot | null }>;

export type ComponentWorkbenchRemoteTaskListResponse =
  ComponentWorkbenchTaskListResponse &
    Readonly<{
      admissions: ReadonlyArray<ComponentWorkbenchRemoteAdmissionSummary>;
      source_incomplete: boolean;
    }>;
