import { invokeDesktopCommand } from "./ipc-client.js";

export type LlmWorkbenchTaskLifecycleState =
  | "queued"
  | "active"
  | "waiting_for_beichen"
  | "cancelling"
  | "finalizing"
  | "terminal";

export type LlmWorkbenchTaskSummary = Readonly<{
  execution_ref: string;
  task_port_ref: string;
  origin_kind:
    | "workbench_user"
    | "beichen"
    | "module"
    | "component"
    | "legacy_adapter";
  lifecycle_state: LlmWorkbenchTaskLifecycleState;
  phase:
    | "initializing"
    | "planning"
    | "executing"
    | "reviewing"
    | "reconciling"
    | null;
  terminal_disposition: "completed" | "failed" | "blocked" | "cancelled" | null;
  display: Readonly<{
    display_locale: "zh-CN" | "en";
    display_name: string;
    display_title: string;
  }>;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
  finalized_at_unix_ms: number | null;
  artifacts: ReadonlyArray<
    Readonly<{
      artifact_ref: string;
      sha256: string;
      media_type: string;
      size_bytes: number;
    }>
  >;
  artifact_count: number;
  artifacts_truncated: boolean;
  errors: ReadonlyArray<
    Readonly<{
      code: string;
      sanitized_summary: string;
      retryable: boolean;
    }>
  >;
  error_count: number;
  errors_truncated: boolean;
}>;

export type LlmWorkbenchTaskListRequest = Readonly<{
  lifecycle_states?: ReadonlyArray<LlmWorkbenchTaskLifecycleState>;
  terminal_dispositions?: ReadonlyArray<
    "completed" | "failed" | "blocked" | "cancelled"
  >;
  limit?: number;
  cursor?: string | null;
}>;

export type LlmWorkbenchTaskListResult = Readonly<{
  schema_version: "2.0";
  operation: "llm.control.observation.task.list.result";
  tasks: ReadonlyArray<LlmWorkbenchTaskSummary>;
  next_cursor: string | null;
}>;

export type LlmWorkbenchTaskGetResult = Readonly<{
  schema_version: "2.0";
  operation: "llm.control.observation.task.get.result";
  execution_ref: string;
  disposition: "active" | "final" | "not_found";
  task: LlmWorkbenchTaskSummary | null;
  observation: LlmWorkbenchTaskObservation | null;
  observation_error: Readonly<{
    code: string;
    message: string;
    retryable: boolean;
  }> | null;
  delivery?: LlmWorkbenchTaskDelivery | null;
  delivery_error?: Readonly<{
    code: string;
    message: string;
    retryable: boolean;
  }> | null;
  error: Readonly<{ code: string; message: string; retryable: boolean }> | null;
}>;

export type LlmWorkbenchTaskDelivery = Readonly<{
  state: "pending" | "accepted" | "dropped";
  acknowledged_at_unix_ms: number | null;
  reason: string | null;
  result_summary: string;
  result_summary_truncated: boolean;
}>;

export type LlmWorkbenchTaskObservation = Readonly<{
  execution_ref: string;
  child_assignments: number;
  child_results: number;
  main_agent: Readonly<{
    agent_ref: string;
    display_name: string;
    logical_state: string | null;
    session_state: string | null;
  }> | null;
  children: ReadonlyArray<
    Readonly<{
      agent_ref: string;
      display_name: string;
      work_disposition: string;
      delivery_state: string;
      resource_state: string;
      parent_review: string;
      report_missing: boolean;
      updated_at_unix_ms: number | null;
    }>
  >;
  children_truncated: boolean;
}>;

export type LlmWorkbenchTranscriptEvent = Readonly<{
  event_id: string;
  sequence: number;
  occurred_at_unix_ms: number;
  kind:
    | "lifecycle"
    | "assistant"
    | "provider"
    | "tool"
    | "child"
    | "error"
    | "terminal"
    | "history";
  status: string;
  summary: string;
  summary_truncated: boolean;
  facts: ReadonlyArray<
    Readonly<{ key: string; value: string | number | boolean }>
  >;
  agent_ref?: string | null;
  agent_name?: string | null;
}>;

export type LlmWorkbenchTaskTranscriptRequest = Readonly<{
  execution_ref: string;
  cursor?: string | null;
  limit?: number;
}>;

export type LlmWorkbenchTaskTranscriptResult = Readonly<{
  schema_version: "2.0";
  operation: "llm.control.observation.task.transcript.result";
  execution_ref: string;
  disposition: "active" | "final" | "not_found";
  history_state: "live" | "cleaned" | "unavailable";
  events: ReadonlyArray<LlmWorkbenchTranscriptEvent>;
  next_cursor: string | null;
  head_event_id: string | null;
  reset_required: boolean;
  error: Readonly<{ code: string; message: string; retryable: boolean }> | null;
  read_failure?: Readonly<{
    stage: "transcript.read";
    exception_type: string;
    validation_model: string | null;
    frame_owner: string;
    frame_function: string;
    frame_line: number;
    issues: ReadonlyArray<
      Readonly<{ location: ReadonlyArray<string | number>; type: string }>
    >;
  }> | null;
}>;

export type BeichenTerminalSnapshot = Readonly<{
  lines: ReadonlyArray<string>;
}>;

export type ActiveWorkbenchDelivery = Readonly<{
  local_task_id: string;
  display_name: string | null;
  state: "waiting" | "delivering";
}>;

export type ActiveWorkbenchDeliveryList = Readonly<{
  tasks: ReadonlyArray<ActiveWorkbenchDelivery>;
}>;

export const terminalRuntime = {
  llmWorkbenchTasks(
    request: LlmWorkbenchTaskListRequest,
  ): Promise<LlmWorkbenchTaskListResult> {
    return invokeDesktopCommand(
      "llm_workbench_task_list",
      "llm.task.list",
      request,
    );
  },
  llmWorkbenchTaskGet(
    executionRef: string,
  ): Promise<LlmWorkbenchTaskGetResult> {
    return invokeDesktopCommand("llm_workbench_task_get", "llm.task.get", {
      execution_ref: executionRef,
    });
  },
  llmWorkbenchTaskTranscript(
    request: LlmWorkbenchTaskTranscriptRequest,
  ): Promise<LlmWorkbenchTaskTranscriptResult> {
    return invokeDesktopCommand(
      "llm_workbench_task_transcript",
      "llm.task.transcript",
      request,
    );
  },
  beichenSnapshot(): Promise<BeichenTerminalSnapshot> {
    return invokeDesktopCommand(
      "beichen_terminal_snapshot",
      "beichen.terminal_snapshot",
      {},
    );
  },
  activeSubagents(): Promise<ActiveWorkbenchDeliveryList> {
    return invokeDesktopCommand(
      "beichen_active_subagents",
      "beichen.active_subagents",
      {},
    );
  },
};
