import type { LlmToolboxAssetBinding } from "../../../../.tmp/yichen-contracts/index.js";
import { componentRuntime } from "./component-runtime.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import { createComponentWorkbenchReadinessSubscription } from "./llm-workbench-readiness.js";
import type { ComponentWorkbenchPrivateTools } from "./private-tool-composition-runtime.js";
import { createLazyPrivateToolScope } from "./private-tool-lazy-scope.js";

/** JSON values accepted by the Workbench business-input/context envelope. */
export type ComponentWorkbenchJsonValue =
  | null
  | boolean
  | number
  | string
  | readonly ComponentWorkbenchJsonValue[]
  | { readonly [key: string]: ComponentWorkbenchJsonValue };

export type ComponentWorkbenchJsonObject = Readonly<{
  [key: string]: ComponentWorkbenchJsonValue;
}>;

export type ComponentLlmWorkbenchScope = Readonly<{
  componentId: string;
  instanceId: string;
  sourcePersonId?: string;
}>;

export type ComponentWorkbenchAcceptanceContract = Readonly<{
  summary: string;
  criteria: ReadonlyArray<string>;
  forbidden_outcomes?: ReadonlyArray<string>;
  output_schema_ref?: string | null;
}>;

/**
 * The file-picker returns this host-owned binding. Components pass it through
 * unchanged; the Desktop host turns the handle into the V2 AssetBinding
 * metadata before dispatching to the Workbench.
 */
export type ComponentWorkbenchAssetBinding = LlmToolboxAssetBinding;

export type ComponentWorkbenchTaskSubmitRequest = Readonly<{
  caller_idempotency_key: string;
  external_task_ref?: string | null;
  goal: string;
  acceptance_contract: ComponentWorkbenchAcceptanceContract;
  context?: ComponentWorkbenchJsonObject;
  asset_bindings?: ReadonlyArray<ComponentWorkbenchAssetBinding>;
  business_input?: ComponentWorkbenchJsonObject;
}>;

export type ComponentWorkbenchTaskGetRequest = Readonly<{
  execution_ref: string;
}>;

export type ComponentWorkbenchTaskListFilters = Readonly<{
  lifecycle_states?: ReadonlyArray<ComponentWorkbenchTaskLifecycleState>;
  terminal_dispositions?: ReadonlyArray<ComponentWorkbenchTerminalDisposition>;
  limit?: number;
  cursor?: string | null;
}>;

export type ComponentWorkbenchTaskCancelRequest = Readonly<{
  caller_idempotency_key: string;
  execution_ref: string;
  reason: string;
}>;

export type ComponentWorkbenchTerminalReportPullRequest = Readonly<{
  limit?: number;
  execution_ref?: string;
}>;

export type ComponentWorkbenchTerminalReportAckRequest = Readonly<{
  caller_idempotency_key: string;
  report_ref: string;
  disposition: ComponentWorkbenchTerminalReportAckDisposition;
  reason?: string | null;
}>;

export type ComponentWorkbenchTaskLifecycleState =
  | "queued"
  | "active"
  | "waiting_for_beichen"
  | "cancelling"
  | "finalizing"
  | "terminal";

export type ComponentWorkbenchTaskPhase =
  | "initializing"
  | "planning"
  | "executing"
  | "reviewing"
  | "reconciling";

export type ComponentWorkbenchTerminalDisposition =
  | "completed"
  | "failed"
  | "blocked"
  | "cancelled";

export type ComponentWorkbenchTaskSubmitDisposition =
  | "admitted"
  | "agent_name_pool_exhausted";

export type ComponentWorkbenchTaskLookupDisposition =
  | "active"
  | "final"
  | "not_found";

export type ComponentWorkbenchTaskCancelDisposition =
  | "cancelling"
  | "already_cancelling"
  | "already_terminal"
  | "not_found";

export type ComponentWorkbenchTerminalReportAckDisposition =
  | "accepted"
  | "dropped";

export type ComponentWorkbenchPortError = Readonly<{
  code: string;
  message: string;
  retryable: boolean;
}>;

export type ComponentWorkbenchDisplaySnapshot = Readonly<{
  display_locale: string;
  display_name: string;
  display_title: string;
}>;

export type ComponentWorkbenchArtifactProjection = Readonly<{
  artifact_ref: string;
  sha256: string;
  media_type: string;
  size_bytes: number;
}>;

export type ComponentWorkbenchProvenanceProjection = Readonly<{
  provenance_ref: string;
  source_kind: string;
  content_sha256: string;
  acquired_at_unix_ms: number;
}>;

export type ComponentWorkbenchTerminalErrorProjection = Readonly<{
  code: string;
  sanitized_summary: string;
  retryable: boolean;
}>;

export type ComponentWorkbenchTaskSummary = Readonly<{
  execution_ref: string;
  task_port_ref: string;
  lifecycle_state: ComponentWorkbenchTaskLifecycleState;
  phase: ComponentWorkbenchTaskPhase | null;
  terminal_disposition: ComponentWorkbenchTerminalDisposition | null;
  display: ComponentWorkbenchDisplaySnapshot;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
  finalized_at_unix_ms?: number | null;
  artifacts?: ReadonlyArray<ComponentWorkbenchArtifactProjection>;
  artifact_count?: number;
  artifacts_truncated?: boolean;
  provenance?: ReadonlyArray<ComponentWorkbenchProvenanceProjection>;
  provenance_count?: number;
  provenance_truncated?: boolean;
  errors?: ReadonlyArray<ComponentWorkbenchTerminalErrorProjection>;
  error_count?: number;
  errors_truncated?: boolean;
}>;

export type ComponentWorkbenchTaskSubmitResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.submit.result";
  caller_idempotency_key: string;
  task_port_ref: string;
  disposition: ComponentWorkbenchTaskSubmitDisposition;
  admitted: boolean;
  retryable: boolean;
  retry_after_unix_ms: number | null;
  execution_ref: string | null;
  lifecycle_state: ComponentWorkbenchTaskLifecycleState | null;
  display: ComponentWorkbenchDisplaySnapshot | null;
  error: ComponentWorkbenchPortError | null;
}>;

export type ComponentWorkbenchTaskGetResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.get.result";
  execution_ref: string;
  disposition: ComponentWorkbenchTaskLookupDisposition;
  task: ComponentWorkbenchTaskSummary | null;
  error: ComponentWorkbenchPortError | null;
}>;

export type ComponentWorkbenchTaskListResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.list.result";
  tasks: ReadonlyArray<ComponentWorkbenchTaskSummary>;
  next_cursor: string | null;
}>;

export type ComponentWorkbenchTaskCancelResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.cancel.result";
  caller_idempotency_key: string;
  execution_ref: string;
  disposition: ComponentWorkbenchTaskCancelDisposition;
  lifecycle_state: ComponentWorkbenchTaskLifecycleState | null;
  error: ComponentWorkbenchPortError | null;
}>;

export type ComponentWorkbenchTerminalReportArtifact = Readonly<{
  artifact_ref: string;
  sha256: string;
  media_type: string;
  size_bytes: number;
}>;

export type ComponentWorkbenchTerminalReportError = Readonly<{
  code: string;
  sanitized_summary: string;
  retryable: boolean;
}>;

export type ComponentWorkbenchTerminalReport = Readonly<{
  schema_version: "terminal-report.v1";
  report_ref: string;
  execution_ref: string;
  external_task_ref: string | null;
  task_port_ref: string;
  result_summary: string;
  terminal_disposition: ComponentWorkbenchTerminalDisposition;
  finalized_at_unix_ms: number;
  acceptance_coverage_verified: boolean;
  required_evidence_committed: boolean;
  structured_self_review_committed: boolean;
  artifacts: ReadonlyArray<ComponentWorkbenchTerminalReportArtifact>;
  artifact_count: number;
  artifacts_truncated: boolean;
  errors: ReadonlyArray<ComponentWorkbenchTerminalReportError>;
  error_count: number;
  errors_truncated: boolean;
  final_record_sha256: string;
  report_sha256: string;
}>;

export type ComponentWorkbenchTerminalReportPullResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.terminal-report.pull.result";
  reports: ReadonlyArray<ComponentWorkbenchTerminalReport>;
}>;

export type ComponentWorkbenchTerminalReportAckResponse = Readonly<{
  schema_version: "2.0";
  operation: "llm.task.terminal-report.ack.result";
  caller_idempotency_key: string;
  report_ref: string;
  disposition: ComponentWorkbenchTerminalReportAckDisposition;
  acknowledged: boolean;
  acknowledged_at_unix_ms: number | null;
  error: ComponentWorkbenchPortError | null;
}>;

export type ComponentWorkbenchReadiness = Readonly<{
  revision: number;
  generation: number;
  available: boolean;
  sourceCurrent: boolean;
}>;

export type ComponentLlmWorkbenchHandle = Readonly<{
  /** Optional local native mechanism; the original public Task wire is unchanged. */
  privateTools?: ComponentWorkbenchPrivateTools;
  /** Local managed-owner hints only; every actual task read remains authorized. */
  subscribeReadiness?: (
    listener: (edge: ComponentWorkbenchReadiness) => void,
  ) => Promise<() => void>;
  taskSubmit(
    request: ComponentWorkbenchTaskSubmitRequest,
  ): Promise<ComponentWorkbenchTaskSubmitResponse>;
  taskGet(
    request: ComponentWorkbenchTaskGetRequest,
  ): Promise<ComponentWorkbenchTaskGetResponse>;
  taskList(
    filters?: ComponentWorkbenchTaskListFilters,
  ): Promise<ComponentWorkbenchTaskListResponse>;
  taskCancel(
    request: ComponentWorkbenchTaskCancelRequest,
  ): Promise<ComponentWorkbenchTaskCancelResponse>;
  terminalReportPull(
    request?: ComponentWorkbenchTerminalReportPullRequest,
  ): Promise<ComponentWorkbenchTerminalReportPullResponse>;
  terminalReportAck(
    request: ComponentWorkbenchTerminalReportAckRequest,
  ): Promise<ComponentWorkbenchTerminalReportAckResponse>;
}>;

const scopedPayload = (scope: ComponentLlmWorkbenchScope) => ({
  contract_version: 2,
  component_id: scope.componentId,
  instance_id: scope.instanceId,
});

// Optional on nonlocal hosts: a remote source must never consume local readiness.
const nativeReadiness: Readonly<{
  subscribeReadiness?: (
    scope: ComponentLlmWorkbenchScope,
    listener: (edge: ComponentWorkbenchReadiness) => void,
  ) => Promise<() => void>;
}> = {
  subscribeReadiness: createComponentWorkbenchReadinessSubscription(
    componentRuntime.status,
  ),
};

const nativePrivateTools: Readonly<{
  privateTools?: (
    scope: ComponentLlmWorkbenchScope,
  ) => ComponentWorkbenchPrivateTools;
}> = {
  privateTools(
    scope: ComponentLlmWorkbenchScope,
  ): ComponentWorkbenchPrivateTools {
    return createLazyPrivateToolScope(scope, async () =>
      (
        await import("./private-tool-native-composition.js")
      ).requireNativePrivateToolComposition(),
    );
  },
};

export const componentLlmWorkbenchRuntime = Object.freeze({
  ...nativeReadiness,
  ...nativePrivateTools,
  taskSubmit(
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchTaskSubmitRequest,
  ): Promise<ComponentWorkbenchTaskSubmitResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_task_submit",
      "component.llm_workbench.task.submit",
      { ...scopedPayload(scope), request },
    );
  },

  taskGet(
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchTaskGetRequest,
  ): Promise<ComponentWorkbenchTaskGetResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_task_get",
      "component.llm_workbench.task.get",
      { ...scopedPayload(scope), request },
    );
  },

  taskList(
    scope: ComponentLlmWorkbenchScope,
    filters: ComponentWorkbenchTaskListFilters = {},
  ): Promise<ComponentWorkbenchTaskListResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_task_list",
      "component.llm_workbench.task.list",
      { ...scopedPayload(scope), request: filters },
    );
  },

  taskCancel(
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchTaskCancelRequest,
  ): Promise<ComponentWorkbenchTaskCancelResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_task_cancel",
      "component.llm_workbench.task.cancel",
      { ...scopedPayload(scope), request },
    );
  },

  terminalReportPull(
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchTerminalReportPullRequest = {},
  ): Promise<ComponentWorkbenchTerminalReportPullResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_terminal_report_pull",
      "component.llm_workbench.task.terminal_report.pull",
      { ...scopedPayload(scope), request },
    );
  },

  terminalReportAck(
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchTerminalReportAckRequest,
  ): Promise<ComponentWorkbenchTerminalReportAckResponse> {
    return invokeDesktopCommand(
      "component_llm_workbench_terminal_report_ack",
      "component.llm_workbench.task.terminal_report.ack",
      { ...scopedPayload(scope), request },
    );
  },
});

export type { LlmToolboxAssetBinding };
