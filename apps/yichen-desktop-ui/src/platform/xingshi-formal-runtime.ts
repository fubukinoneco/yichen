import type { JobRecord } from "../../../../.tmp/yichen-contracts/index.js";

import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { XingshiFormalGraphProjection } from "./xingshi-formal-graph.js";
import { invokeMigrationUi, type MigrationUiAction, type MigrationUiPayload } from "./xingshi-migration-runtime.js";
import { BACKUP_UI_ACTIONS, invokeBackupUi, validBackupUiPayload, type BackupUiAction, type BackupUiPayload } from "./xingshi-backup-runtime.js";

export type {
  XingshiFormalGraphEdge,
  XingshiFormalGraphNode,
  XingshiFormalGraphProjection,
} from "./xingshi-formal-graph.js";

export const XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE =
  "yichen.beichen.xingshi_formal";
export const XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE =
  "yichen.desktop.xingshi_formal";
export const XINGSHI_FORMAL_BRIDGE_VERSION = 1;
export const XINGSHI_FORMAL_BRIDGE_MAX_MESSAGE_BYTES = 64 * 1024;
export const XINGSHI_FORMAL_BRIDGE_MAINTENANCE_MAX_MESSAGE_BYTES = 384 * 1024;

export const XINGSHI_FORMAL_BRIDGE_ACTIONS = [
  "health",
  "graph_read",
  "settings_get",
  "settings_update",
  "run_once",
  "get",
  "cancel",
  "followup_retry",
  "business_query",
  "business_save",
  "business_get",
  "memory_maintenance_target",
  "memory_maintain",
  "organizer_schedule_status",
  "manual_status",
  "external_access_status",
  "migration_export", "migration_import", "migration_status", "migration_confirm", "migration_save",
  ...BACKUP_UI_ACTIONS,
] as const;

export type XingshiFormalBridgeAction =
  (typeof XINGSHI_FORMAL_BRIDGE_ACTIONS)[number];

export type XingshiFormalTaskKind =
  | "daily_event"
  | "daily_cognition_and_temporary_knowledge"
  | "daily_relationship_and_organization"
  | "weekly_journal"
  | "monthly_journal"
  | "yearly_journal"
  | "monthly_backup";

export type XingshiFormalRunStatus =
  | "pending"
  | "running"
  | "blocked"
  | "completed"
  | "completed_noop"
  | "failed"
  | "cancelled";

export type XingshiFormalRunSupersessionKind =
  | "cancelled_rerun"
  | "late_amendment"
  | "manual_rerun";

export type XingshiFormalSettings = Readonly<{
  workspace_id: string;
  enabled: boolean;
  timezone_name: string;
  binding_profile_id: string;
  revision: number;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
}>;

export type XingshiFormalRun = Readonly<{
  run_id: string;
  job_id: string;
  workspace_id: string;
  task_kind: XingshiFormalTaskKind;
  period_key: string;
  generation: number;
  supersedes_run_id: string | null;
  supersession_kind: XingshiFormalRunSupersessionKind | null;
  trigger_kind: string;
  status: XingshiFormalRunStatus;
  timezone_name: string;
  window_start_unix_ms: number;
  window_end_exclusive_unix_ms: number;
  graph_id: string;
  graph_hash: string;
  binding_version: number;
  prompt_bundle_hash: string;
  output_contract_version: number;
  route: unknown;
  source_manifest_sha256: string | null;
  source_fingerprint_sha256: string | null;
  error_code: string | null;
  revision: number;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
}>;

export type XingshiFormalHealth = Readonly<{
  task_group_id: string;
  task_group_title: string;
  binding_profile_id: string;
  runtime_ready: boolean;
  ready_node_ids: ReadonlyArray<string>;
  worker_alive: boolean;
  scheduler_alive: boolean;
  postgres_ready: boolean;
  beichen_analysis_ready: boolean;
  backup_ready: boolean;
  analysis_tasks_ready: boolean;
  cognition_retrieval_mode: string;
  cognition_retrieval_degraded: boolean;
  settings_revision: number | null;
  pending_runs: number;
  running_runs: number;
  blocked_runs: number;
  failed_runs: number;
  oldest_active_updated_at_unix_ms: number | null;
  last_heartbeat_unix_ms: number | null;
  last_success_unix_ms: number | null;
  last_error_code: string | null;
  current_run_id: string | null;
  current_job_id: string | null;
  current_lease_observed_unix_ms: number | null;
  next_due_at_unix_ms: number | null;
  blocked_reason: string | null;
}>;

export type XingshiFormalSettingsUpdateRequest = Readonly<{
  enabled: boolean;
  timezone_name: string;
  expected_revision: number;
}>;

export type XingshiFormalRunOnceRequest = Readonly<{
  task_kind: XingshiFormalTaskKind;
  period_key: string;
}>;

export type XingshiFormalRunOnceResult = Readonly<{
  task_group_id: string;
  run_id: string;
  job_id: string;
  duplicate: boolean;
}>;

export type XingshiFormalGetRequest = Readonly<{
  run_id: string;
}>;

export type XingshiFormalGetResult = Readonly<{
  run: XingshiFormalRun;
  job: JobRecord | null;
}>;

export type XingshiManualRunStatus = Readonly<{
  run_id: string;
  job_id: string;
  task_kind: XingshiFormalTaskKind;
  period_key: string;
  status: XingshiFormalRunStatus;
  job_state: JobRecord["state"];
  job_revision: number;
  created_at_unix_ms: number;
  updated_at_unix_ms?: number;
  phase: string | null;
  phase_state?: string | null;
  phase_attempt?: number | null;
  phase_max_attempts?: number | null;
  phase_started_at_unix_ms?: number | null;
  retry_at_unix_ms?: number | null;
  progress: JobRecord["progress"];
  error_code: string | null;
  error_cause_code?: string | null;
  completion_confirmed: boolean;
  completed_at_unix_ms: number | null;
  source_cutoff_unix_ms: number | null;
  in_flight: boolean;
  can_retry_followup: boolean;
}>;

export type XingshiManualTaskStatus = Readonly<{
  task_kind: XingshiFormalTaskKind;
  period_key: string;
  last_completed_at_unix_ms: number | null;
  last_completed_cutoff_unix_ms: number | null;
  earliest_available_at_unix_ms?: number | null;
  completed_this_period: boolean;
  can_start: boolean;
  disabled_reason: "in_flight" | "interval_too_short" | "period_completed"
    | "postgres_not_ready" | "runtime_not_ready" | "worker_not_ready"
    | "scheduler_not_ready" | "model_not_ready" | "no_memory_yet"
    | "before_first_memory_period" | null;
  active_run: XingshiManualRunStatus | null;
  last_attempt: XingshiManualRunStatus | null;
}>;

export type XingshiManualStatusRequest = Readonly<{ run_id?: string }>;
export type XingshiExternalAccessStatus = Readonly<{
  schema_version: 1;
  state: "available" | "locked" | "unknown";
  reason: string | null;
  observed_at_unix_ms: number;
  person_id: string;
  personal_workspace_id: string;
  runtime_generation: number;
  lifecycle_token: string | null;
}>;
export type XingshiManualStatusResult = Readonly<{
  schema_version: 1;
  observed_at_unix_ms: number;
  timezone_name: string;
}> & (
  | Readonly<{ kind: "overview"; tasks: ReadonlyArray<XingshiManualTaskStatus> }>
  | Readonly<{ kind: "run"; run: XingshiManualRunStatus }>
);

export type XingshiFormalCancelRequest = Readonly<{
  job_id: string;
  expected_revision: number;
}>;

export const XINGSHI_FORMAL_BUSINESS_DATASETS = [
  "event_records",
  "daily_events",
  "formal_memory",
  "formal_memory_dialogue",
  "cognition_fast_map",
  "cognition_records",
  "temporary_knowledge",
  "relationship_records",
  "social_organizations",
  "social_organization_memberships",
  "weekly_journals",
  "monthly_journals",
  "yearly_journals",
  "relationship_person_edges",
  "relationship_account_bindings",
] as const;

export type XingshiFormalBusinessDataset =
  (typeof XINGSHI_FORMAL_BUSINESS_DATASETS)[number];

type XingshiFormalBusinessQueryBase = Readonly<{
  query_text: string | null;
  limit: number;
  offset: number;
  max_output_bytes: number;
}>;

export type XingshiFormalBusinessQueryRequest =
  | Readonly<
      XingshiFormalBusinessQueryBase & {
        dataset: "social_organization_memberships";
        organization_id: string;
      }
    >
  | Readonly<
      XingshiFormalBusinessQueryBase & {
        dataset: Exclude<
          XingshiFormalBusinessDataset,
          "social_organization_memberships"
        >;
        organization_id?: never;
      }
    >;

export type XingshiFormalBusinessQueryResult = Readonly<{
  dataset: XingshiFormalBusinessDataset;
  records: ReadonlyArray<unknown>;
  limit: number;
  offset: number;
  next_offset: number | null;
  output_bytes: number;
  truncated: boolean;
  total: number;
  page_count: number;
  page_size: number;
  has_more: boolean;
  page_complete: true;
}>;

export const XINGSHI_FORMAL_BUSINESS_MUTATION_DATASETS = [
  "event_records",
  "cognition_records",
  "temporary_knowledge",
  "relationship_records",
  "social_organizations",
  "weekly_journals",
  "monthly_journals",
  "yearly_journals",
] as const;

export type XingshiFormalBusinessMutationDataset =
  (typeof XINGSHI_FORMAL_BUSINESS_MUTATION_DATASETS)[number];

export type XingshiFormalBusinessSaveMutation = Readonly<{
  dataset: XingshiFormalBusinessMutationDataset;
  action: string;
  record_id: string | null;
  person_id: string | null;
  expected_modified_at: string | null;
  payload: Record<string, unknown> | null;
  reason: string;
  source_refs: ReadonlyArray<string>;
}>;

export type XingshiFormalBusinessSaveRequest = Readonly<{
  mutation_id: string;
  password: string;
  mutation: XingshiFormalBusinessSaveMutation;
}>;

export type XingshiFormalBusinessSaveResult = Readonly<{
  receipt: Readonly<{
    dataset: XingshiFormalBusinessMutationDataset;
    action: string;
    disposition: string;
    record_id: string;
    person_id: string | null;
    revision: number | null;
    mutation_id: string;
  }>;
  candidate_sha256: string;
  reauth_receipt_id: string;
  readback: Readonly<{
    dataset: XingshiFormalBusinessMutationDataset;
    record_id: string;
    modified_at: string;
  }> | null;
}>;

// The native data page currently uses exact reads only for a selected social
// relationship. Keep its bridge surface narrow while the broader detail UI is
// completed in the later frontend pass.
export type XingshiFormalBusinessGetDataset =
  | "event_records"
  | "daily_events"
  | "formal_memory"
  | "cognition_records"
  | "temporary_knowledge"
  | "relationship_records"
  | "social_organizations"
  | "weekly_journals"
  | "monthly_journals"
  | "yearly_journals";

export type XingshiFormalBusinessGetRequest = Readonly<{
  dataset: XingshiFormalBusinessGetDataset;
  record_id: string;
  modified_at: string;
  byte_offset: number;
  max_output_bytes: number;
}>;

export type XingshiFormalBusinessGetResult = Readonly<{
  dataset: XingshiFormalBusinessGetDataset;
  record_id: string;
  modified_at: string;
  byte_offset: number;
  chunk_text: string;
  chunk_bytes: number;
  total_bytes: number;
  next_offset: number | null;
}>;

export type XingshiFormalMemoryZones = Readonly<{
  zone_schema_version: number;
  canonical_memory_id: string;
  path: unknown;
  memory_type: string;
  source_identity: unknown;
  body_parts: ReadonlyArray<unknown>;
  relations: ReadonlyArray<unknown>;
  memory_status: unknown;
}>;

export type XingshiFormalMemoryMaintenanceTargetRequest = Readonly<{
  canonical_memory_id: string;
}>;

export type XingshiFormalMemoryMaintenanceTarget = Readonly<{
  workspace_id: string;
  canonical_memory_id: string;
  modified_at: string;
  zones: XingshiFormalMemoryZones;
  created_at: string;
}>;

export type XingshiFormalMemoryMaintainRequest = Readonly<{
  actor_person_id: string;
  password: string;
  canonical_memory_id: string;
  expected_modified_at: string;
  action: "update" | "tombstone";
  zones: XingshiFormalMemoryZones | null;
  reason: string;
}>;

export type XingshiOrganizerTaskScheduleStatus = Readonly<{
  task_kind:
    | "daily_event"
    | "daily_cognition_and_temporary_knowledge"
    | "daily_relationship_and_organization"
    | "weekly"
    | "monthly"
    | "yearly"
    | "monthly_backup";
  requires_model: boolean;
  last_completed_cutoff_unix_ms: number | null;
  next_due_at_unix_ms: number | null;
  missing_or_pending: boolean;
  source_marker_kind: string;
  last_successful_m01_cutoff_seq: number | null;
  last_successful_organizer_input_cutoff_seq: number | null;
  last_successful_source_manifest_sha256: string | null;
  last_successful_organizer_input_seq: number | null;
  last_successful_memory_id: string | null;
  last_successful_memory_revision: number | null;
  pending_source_run_id: string | null;
  pending_m01_cutoff_seq: number | null;
  pending_organizer_input_cutoff_seq: number | null;
  pending_source_manifest_sha256: string | null;
  pending_plan_count: number;
  backup_last_change_seq: number | null;
}>;

export type XingshiOrganizerScheduleStatus = Readonly<{
  schema_version: 2;
  workspace_id: string;
  observed_at_unix_ms: number;
  task_statuses: ReadonlyArray<XingshiOrganizerTaskScheduleStatus>;
}>;

export const XINGSHI_FORMAL_COMMANDS = Object.freeze({
  health: Object.freeze({
    tauriCommand: "xingshi_formal_health",
    protocolCommand: "xingshi.formal.health",
  }),
  graph_read: Object.freeze({
    tauriCommand: "xingshi_formal_graph_read",
    protocolCommand: "xingshi.formal.graph.read",
  }),
  settings_get: Object.freeze({
    tauriCommand: "xingshi_formal_settings_get",
    protocolCommand: "xingshi.formal.settings.get",
  }),
  settings_update: Object.freeze({
    tauriCommand: "xingshi_formal_settings_update",
    protocolCommand: "xingshi.formal.settings.update",
  }),
  run_once: Object.freeze({
    tauriCommand: "xingshi_formal_run_once",
    protocolCommand: "xingshi.formal.run_once",
  }),
  get: Object.freeze({
    tauriCommand: "xingshi_formal_get",
    protocolCommand: "xingshi.formal.get",
  }),
  cancel: Object.freeze({
    tauriCommand: "xingshi_formal_cancel",
    protocolCommand: "xingshi.formal.cancel",
  }),
  followup_retry: Object.freeze({
    tauriCommand: "xingshi_formal_followup_retry",
    protocolCommand: "xingshi.formal.followup_retry",
  }),
  business_query: Object.freeze({
    tauriCommand: "xingshi_formal_business_query",
    protocolCommand: "xingshi.formal.business.query",
  }),
  business_save: Object.freeze({
    tauriCommand: "xingshi_formal_business_save",
    protocolCommand: "xingshi.formal.business.save",
  }),
  business_get: Object.freeze({
    tauriCommand: "xingshi_formal_business_get",
    protocolCommand: "xingshi.formal.business.get",
  }),
  organizer_schedule_status: Object.freeze({
    tauriCommand: "xingshi_organizer_schedule_status",
    protocolCommand: "xingshi.organizer.schedule.status",
  }),
  manual_status: Object.freeze({
    tauriCommand: "xingshi_manual_status",
    protocolCommand: "xingshi.manual.status",
  }),
  external_access_status: Object.freeze({
    tauriCommand: "xingshi_external_access_status",
    protocolCommand: "xingshi.formal.external_access.status",
  }),
  memory_maintenance_target: Object.freeze({
    tauriCommand: "xingshi_formal_memory_maintenance_target",
    protocolCommand: "xingshi.formal.memory.maintenance.target",
  }),
  memory_maintain: Object.freeze({
    tauriCommand: "xingshi_formal_memory_maintain",
    protocolCommand: "xingshi.formal.memory.maintain",
  }),
});

export interface XingshiFormalRuntimePort {
  backup?(action: BackupUiAction, payload: BackupUiPayload): Promise<unknown>;
  migration?(action: MigrationUiAction, payload: MigrationUiPayload): Promise<unknown>;
  health(): Promise<XingshiFormalHealth>;
  graphRead(): Promise<XingshiFormalGraphProjection>;
  settingsGet(): Promise<XingshiFormalSettings>;
  settingsUpdate(
    request: XingshiFormalSettingsUpdateRequest,
  ): Promise<XingshiFormalSettings>;
  runOnce(
    request: XingshiFormalRunOnceRequest,
  ): Promise<XingshiFormalRunOnceResult>;
  get(request: XingshiFormalGetRequest): Promise<XingshiFormalGetResult>;
  cancel(request: XingshiFormalCancelRequest): Promise<JobRecord>;
  followupRetry?(request: XingshiFormalCancelRequest): Promise<JobRecord>;
  businessQuery(
    request: XingshiFormalBusinessQueryRequest,
  ): Promise<XingshiFormalBusinessQueryResult>;
  businessSave(
    request: XingshiFormalBusinessSaveRequest,
  ): Promise<XingshiFormalBusinessSaveResult>;
  businessGet(
    request: XingshiFormalBusinessGetRequest,
  ): Promise<XingshiFormalBusinessGetResult>;
  organizerScheduleStatus(): Promise<XingshiOrganizerScheduleStatus>;
  manualStatus?(request: XingshiManualStatusRequest): Promise<XingshiManualStatusResult>;
  externalAccessStatus?(): Promise<XingshiExternalAccessStatus>;
  memoryMaintenanceTarget(
    request: XingshiFormalMemoryMaintenanceTargetRequest,
  ): Promise<XingshiFormalMemoryMaintenanceTarget>;
  memoryMaintain(request: XingshiFormalMemoryMaintainRequest): Promise<unknown>;
}

export type XingshiFormalCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createXingshiFormalRuntime(
  invokeCommand: XingshiFormalCommandInvoker,
): XingshiFormalRuntimePort {
  return {
    backup: (action, payload) => invokeBackupUi(action, payload, invokeCommand),
    migration: invokeMigrationUi,
    health() {
      const command = XINGSHI_FORMAL_COMMANDS.health;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    graphRead() {
      const command = XINGSHI_FORMAL_COMMANDS.graph_read;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    settingsGet() {
      const command = XINGSHI_FORMAL_COMMANDS.settings_get;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    settingsUpdate(request) {
      const command = XINGSHI_FORMAL_COMMANDS.settings_update;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    runOnce(request) {
      const command = XINGSHI_FORMAL_COMMANDS.run_once;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    get(request) {
      const command = XINGSHI_FORMAL_COMMANDS.get;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    cancel(request) {
      const command = XINGSHI_FORMAL_COMMANDS.cancel;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    followupRetry(request) {
      const command = XINGSHI_FORMAL_COMMANDS.followup_retry;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
    },
    businessQuery(request) {
      const command = XINGSHI_FORMAL_COMMANDS.business_query;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    businessSave(request) {
      const command = XINGSHI_FORMAL_COMMANDS.business_save;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    businessGet(request) {
      const command = XINGSHI_FORMAL_COMMANDS.business_get;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    organizerScheduleStatus() {
      const command = XINGSHI_FORMAL_COMMANDS.organizer_schedule_status;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    manualStatus(request) {
      const command = XINGSHI_FORMAL_COMMANDS.manual_status;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
    },
    externalAccessStatus() {
      const command = XINGSHI_FORMAL_COMMANDS.external_access_status;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    memoryMaintenanceTarget(request) {
      const command = XINGSHI_FORMAL_COMMANDS.memory_maintenance_target;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    memoryMaintain(request) {
      const command = XINGSHI_FORMAL_COMMANDS.memory_maintain;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
  };
}

export const xingshiFormalRuntime =
  createXingshiFormalRuntime(invokeDesktopCommand);

type BridgeRequestBase<
  TAction extends XingshiFormalBridgeAction,
  TPayload,
> = Readonly<{
  source: typeof XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE;
  version: typeof XINGSHI_FORMAL_BRIDGE_VERSION;
  request_id: string;
  action: TAction;
  payload: TPayload;
}>;

export type XingshiFormalBridgeRequest =
  | BridgeRequestBase<BackupUiAction, BackupUiPayload>
  | BridgeRequestBase<MigrationUiAction, MigrationUiPayload>
  | BridgeRequestBase<"health", Readonly<Record<string, never>>>
  | BridgeRequestBase<"graph_read", Readonly<Record<string, never>>>
  | BridgeRequestBase<"settings_get", Readonly<Record<string, never>>>
  | BridgeRequestBase<"settings_update", XingshiFormalSettingsUpdateRequest>
  | BridgeRequestBase<"run_once", XingshiFormalRunOnceRequest>
  | BridgeRequestBase<"manual_status", XingshiManualStatusRequest>
  | BridgeRequestBase<"external_access_status", Readonly<Record<string, never>>>
  | BridgeRequestBase<"get", XingshiFormalGetRequest>
  | BridgeRequestBase<"cancel", XingshiFormalCancelRequest>
  | BridgeRequestBase<"followup_retry", XingshiFormalCancelRequest>
  | BridgeRequestBase<"business_query", XingshiFormalBusinessQueryRequest>
  | BridgeRequestBase<"business_save", XingshiFormalBusinessSaveRequest>
  | BridgeRequestBase<"business_get", XingshiFormalBusinessGetRequest>
  | BridgeRequestBase<
      "memory_maintenance_target",
      XingshiFormalMemoryMaintenanceTargetRequest
    >
  | BridgeRequestBase<"memory_maintain", XingshiFormalMemoryMaintainRequest>
  | BridgeRequestBase<
      "organizer_schedule_status",
      Readonly<Record<string, never>>
    >;

export type XingshiFormalBridgeResponse =
  | Readonly<{
      source: typeof XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE;
      version: typeof XINGSHI_FORMAL_BRIDGE_VERSION;
      request_id: string;
      ok: true;
      result: unknown;
    }>
  | Readonly<{
      source: typeof XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE;
      version: typeof XINGSHI_FORMAL_BRIDGE_VERSION;
      request_id: string;
      ok: false;
      error_code: string;
    }>;

export type XingshiFormalDisplayScope = Readonly<{
  person_id: string;
  personal_workspace_id: string;
  identity_epoch: number;
  worker_generation: number;
}>;

export type XingshiFormalBridgeReady = Readonly<{
  source: typeof XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE;
  version: typeof XINGSHI_FORMAL_BRIDGE_VERSION;
  ready: true;
  display_scope?: XingshiFormalDisplayScope;
}>;

export type XingshiFormalBridgeDecodeResult =
  | Readonly<{ status: "ignored" }>
  | Readonly<{
      status: "rejected";
      requestId: string;
      errorCode:
        | "xingshi.formal.bridge.invalid_request"
        | "xingshi.formal.bridge.unsupported_action";
    }>
  | Readonly<{
      status: "accepted";
      request: XingshiFormalBridgeRequest;
    }>;

const REQUEST_KEYS = [
  "action",
  "payload",
  "request_id",
  "source",
  "version",
] as const;
const EMPTY_PAYLOAD_KEYS: ReadonlyArray<string> = [];
const SETTINGS_UPDATE_KEYS = [
  "enabled",
  "expected_revision",
  "timezone_name",
] as const;
const RUN_ONCE_KEYS = ["period_key", "task_kind"] as const;
const GET_KEYS = ["run_id"] as const;
const CANCEL_KEYS = ["expected_revision", "job_id"] as const;
const BUSINESS_QUERY_KEYS = [
  "dataset",
  "limit",
  "max_output_bytes",
  "offset",
  "query_text",
] as const;
const BUSINESS_GET_KEYS = [
  "byte_offset",
  "dataset",
  "max_output_bytes",
  "modified_at",
  "record_id",
] as const;
const BUSINESS_SAVE_KEYS = ["mutation", "mutation_id", "password"] as const;
const BUSINESS_SAVE_MUTATION_KEYS = [
  "action",
  "dataset",
  "expected_modified_at",
  "payload",
  "person_id",
  "reason",
  "record_id",
  "source_refs",
] as const;
const ORGANIZATION_MEMBERSHIP_QUERY_KEYS = [
  ...BUSINESS_QUERY_KEYS,
  "organization_id",
] as const;
const MEMORY_MAINTENANCE_TARGET_KEYS = ["canonical_memory_id"] as const;
const MEMORY_MAINTAIN_KEYS = [
  "action",
  "canonical_memory_id",
  "expected_modified_at",
  "password",
  "reason",
  "actor_person_id",
  "zones",
] as const;
const REQUEST_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const TASK_KINDS = new Set<XingshiFormalTaskKind>([
  "daily_event",
  "daily_cognition_and_temporary_knowledge",
  "daily_relationship_and_organization",
  "weekly_journal",
  "monthly_journal",
  "yearly_journal",
  "monthly_backup",
]);
const BUSINESS_DATASETS = new Set<XingshiFormalBusinessDataset>(
  XINGSHI_FORMAL_BUSINESS_DATASETS,
);
const BUSINESS_MUTATION_DATASETS =
  new Set<XingshiFormalBusinessMutationDataset>(
    XINGSHI_FORMAL_BUSINESS_MUTATION_DATASETS,
  );
const BUSINESS_GET_DATASETS = new Set<XingshiFormalBusinessGetDataset>([
  "event_records",
  "daily_events",
  "formal_memory",
  "cognition_records",
  "temporary_knowledge",
  "relationship_records",
  "social_organizations",
  "weekly_journals",
  "monthly_journals",
  "yearly_journals",
]);

export function xingshiFormalBridgeOrigin(frontendUrl: string): string {
  let url: URL;
  try {
    url = new URL(frontendUrl);
  } catch {
    throw new Error("xingshi.formal.bridge.invalid_frontend_url");
  }
  const loopback =
    url.hostname === "127.0.0.1" ||
    url.hostname === "localhost" ||
    url.hostname === "[::1]";
  if (
    url.protocol !== "http:" ||
    !loopback ||
    url.port === "" ||
    url.username !== "" ||
    url.password !== ""
  ) {
    throw new Error("xingshi.formal.bridge.invalid_frontend_url");
  }
  return url.origin;
}

export function isTrustedXingshiFormalBridgeEvent(
  event: Readonly<{ source: unknown; origin: string }>,
  expectedSource: unknown,
  expectedOrigin: string,
): boolean {
  return (
    expectedSource !== null &&
    expectedSource !== undefined &&
    event.source === expectedSource &&
    event.origin === expectedOrigin
  );
}

export function decodeXingshiFormalBridgeRequest(
  value: unknown,
): XingshiFormalBridgeDecodeResult {
  if (
    !isPlainRecord(value) ||
    !hasExactKeys(value, REQUEST_KEYS) ||
    encodedMessageBytes(value) > bridgeRequestLimit(value)
  ) {
    return { status: "ignored" };
  }
  if (
    value.source !== XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE ||
    value.version !== XINGSHI_FORMAL_BRIDGE_VERSION ||
    !validRequestId(value.request_id)
  ) {
    return { status: "ignored" };
  }
  const requestId = value.request_id;
  if (
    typeof value.action !== "string" ||
    !XINGSHI_FORMAL_BRIDGE_ACTIONS.includes(
      value.action as XingshiFormalBridgeAction,
    )
  ) {
    return {
      status: "rejected",
      requestId,
      errorCode: "xingshi.formal.bridge.unsupported_action",
    };
  }
  const action = value.action as XingshiFormalBridgeAction;
  const payload = value.payload;
  if (!validPayload(action, payload)) {
    return {
      status: "rejected",
      requestId,
      errorCode: "xingshi.formal.bridge.invalid_request",
    };
  }
  return {
    status: "accepted",
    request: {
      source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: requestId,
      action,
      payload,
    } as XingshiFormalBridgeRequest,
  };
}

export function xingshiFormalBridgeFailure(
  requestId: string,
  errorCode: string,
): XingshiFormalBridgeResponse {
  return {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    request_id: requestId,
    ok: false,
    error_code: safeBridgeErrorCode(errorCode),
  };
}

export function xingshiFormalBridgeReady(displayScope?: XingshiFormalDisplayScope): XingshiFormalBridgeReady {
  return {
    source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
    version: XINGSHI_FORMAL_BRIDGE_VERSION,
    ready: true,
    ...(displayScope ? { display_scope: displayScope } : {}),
  };
}

export async function dispatchXingshiFormalBridgeRequest(
  request: XingshiFormalBridgeRequest,
  runtime: XingshiFormalRuntimePort = xingshiFormalRuntime,
): Promise<XingshiFormalBridgeResponse> {
  try {
    let result: unknown;
    switch (request.action) {
      case "backup_reference_open": case "backup_reference": case "repair_owner": case "repair_proposals": case "repair_confirm":
        if (!runtime.backup) throw new DesktopRuntimeError("xingshi.backup.gateway_unavailable", "");
        result = await runtime.backup(request.action, request.payload);
        break;
      case "migration_export": case "migration_import": case "migration_status": case "migration_confirm": case "migration_save":
        if (!runtime.migration) throw "xingshi.migration.native_backend_unavailable";
        result = await runtime.migration(request.action, request.payload);
        break;
      case "health":
        result = await runtime.health();
        break;
      case "graph_read":
        result = await runtime.graphRead();
        break;
      case "settings_get":
        result = await runtime.settingsGet();
        break;
      case "settings_update":
        result = await runtime.settingsUpdate(request.payload);
        break;
      case "run_once":
        result = await runtime.runOnce(request.payload);
        break;
      case "get":
        result = await runtime.get(request.payload);
        break;
      case "cancel":
        result = await runtime.cancel(request.payload);
        break;
      case "followup_retry":
        if (!runtime.followupRetry) throw new DesktopRuntimeError("xingshi.formal_followup_retry_rejected", "");
        result = await runtime.followupRetry(request.payload);
        break;
      case "business_query":
        result = await runtime.businessQuery(request.payload);
        break;
      case "business_save":
        result = await runtime.businessSave(request.payload);
        break;
      case "business_get":
        result = await runtime.businessGet(request.payload);
        break;
      case "memory_maintenance_target":
        result = await runtime.memoryMaintenanceTarget(request.payload);
        break;
      case "memory_maintain":
        result = await runtime.memoryMaintain(request.payload);
        break;
      case "organizer_schedule_status":
        result = await runtime.organizerScheduleStatus();
        break;
      case "manual_status":
        if (!runtime.manualStatus) throw new DesktopRuntimeError("xingshi.manual.status_unavailable", "");
        result = await runtime.manualStatus(request.payload);
        break;
      case "external_access_status":
        if (!runtime.externalAccessStatus) throw new DesktopRuntimeError("xingshi.formal.external_access_unknown", "");
        result = await runtime.externalAccessStatus();
        break;
    }
    const response: XingshiFormalBridgeResponse = {
      source: XINGSHI_FORMAL_BRIDGE_RESPONSE_SOURCE,
      version: XINGSHI_FORMAL_BRIDGE_VERSION,
      request_id: request.request_id,
      ok: true,
      result,
    };
    return encodedMessageBytes(response) <= bridgeResponseLimit(request.action)
      ? response
      : xingshiFormalBridgeFailure(
          request.request_id,
          "xingshi.formal.bridge.response_too_large",
        );
  } catch (error: unknown) {
    return xingshiFormalBridgeFailure(
      request.request_id,
      error instanceof DesktopRuntimeError
        ? error.code
        : typeof error === "string" && error.startsWith("xingshi.migration.") ? error
        : "xingshi.formal.bridge.command_failed",
    );
  }
}

function validPayload(
  action: XingshiFormalBridgeAction,
  payload: unknown,
): payload is XingshiFormalBridgeRequest["payload"] {
  if (!isPlainRecord(payload)) return false;
  switch (action) {
    case "backup_reference_open": case "backup_reference": case "repair_owner": case "repair_proposals": case "repair_confirm":
      return validBackupUiPayload(action, payload);
    case "migration_export": case "migration_import":
      return hasExactKeys(payload,["click_key"]) && typeof payload.click_key === "string" && /^[A-Za-z0-9-]{1,160}$/.test(payload.click_key);
    case "migration_status": case "migration_save":
      return hasExactKeys(payload,["operation_id"]) && typeof payload.operation_id === "string" && /^[0-9a-f]{64}$/.test(payload.operation_id);
    case "migration_confirm":
      return hasExactKeys(payload,["operation_id","candidate_sha256","password"]) && typeof payload.operation_id === "string" && /^[0-9a-f]{64}$/.test(payload.operation_id)
        && typeof payload.candidate_sha256 === "string" && /^[0-9a-f]{64}$/.test(payload.candidate_sha256)
        && typeof payload.password === "string" && payload.password.length <= 1024;
    case "health":
    case "graph_read":
    case "settings_get":
    case "organizer_schedule_status":
    case "external_access_status":
      return hasExactKeys(payload, EMPTY_PAYLOAD_KEYS);
    case "settings_update":
      return (
        hasExactKeys(payload, SETTINGS_UPDATE_KEYS) &&
        typeof payload.enabled === "boolean" &&
        validIdentifier(payload.timezone_name) &&
        validRevision(payload.expected_revision)
      );
    case "run_once":
      return (
        hasExactKeys(payload, RUN_ONCE_KEYS) &&
        typeof payload.task_kind === "string" &&
        TASK_KINDS.has(payload.task_kind as XingshiFormalTaskKind) &&
        validIdentifier(payload.period_key)
      );
    case "manual_status":
      return hasExactKeys(payload, EMPTY_PAYLOAD_KEYS)
        || (hasExactKeys(payload, GET_KEYS) && validIdentifier(payload.run_id));
    case "get":
      return hasExactKeys(payload, GET_KEYS) && validIdentifier(payload.run_id);
    case "cancel":
    case "followup_retry":
      return (
        hasExactKeys(payload, CANCEL_KEYS) &&
        validIdentifier(payload.job_id) &&
        validRevision(payload.expected_revision)
      );
    case "business_query": {
      const organizationMembershipQuery =
        payload.dataset === "social_organization_memberships";
      return (
        hasExactKeys(
          payload,
          organizationMembershipQuery
            ? ORGANIZATION_MEMBERSHIP_QUERY_KEYS
            : BUSINESS_QUERY_KEYS,
        ) &&
        typeof payload.dataset === "string" &&
        BUSINESS_DATASETS.has(
          payload.dataset as XingshiFormalBusinessDataset,
        ) &&
        (!organizationMembershipQuery ||
          validIdentifier(payload.organization_id)) &&
        (payload.query_text === null ||
          (typeof payload.query_text === "string" &&
            new TextEncoder().encode(payload.query_text).length <= 4_096 &&
            !hasControlCharacter(payload.query_text))) &&
        Number.isSafeInteger(payload.limit) &&
        typeof payload.limit === "number" &&
        payload.limit >= 1 &&
        payload.limit <= 100 &&
        Number.isSafeInteger(payload.offset) &&
        typeof payload.offset === "number" &&
        payload.offset >= 0 &&
        payload.offset % payload.limit === 0 &&
        Number.isSafeInteger(payload.max_output_bytes) &&
        typeof payload.max_output_bytes === "number" &&
        payload.max_output_bytes >= 1_024 &&
        payload.max_output_bytes <= 40_960
      );
    }
    case "business_save":
      return (
        hasExactKeys(payload, BUSINESS_SAVE_KEYS) &&
        validIdentifier(payload.mutation_id) &&
        validPassword(payload.password) &&
        validBusinessSaveMutation(payload.mutation)
      );
    case "business_get":
      return (
        hasExactKeys(payload, BUSINESS_GET_KEYS) &&
        typeof payload.dataset === "string" &&
        BUSINESS_GET_DATASETS.has(
          payload.dataset as XingshiFormalBusinessGetDataset,
        ) &&
        validIdentifier(payload.record_id) &&
        validZonedTimestamp(payload.modified_at) &&
        Number.isSafeInteger(payload.byte_offset) &&
        typeof payload.byte_offset === "number" &&
        payload.byte_offset >= 0 &&
        payload.byte_offset <= 536_870_912 &&
        Number.isSafeInteger(payload.max_output_bytes) &&
        typeof payload.max_output_bytes === "number" &&
        payload.max_output_bytes >= 1_024 &&
        payload.max_output_bytes <= 32_768
      );
    case "memory_maintenance_target":
      return (
        hasExactKeys(payload, MEMORY_MAINTENANCE_TARGET_KEYS) &&
        validIdentifier(payload.canonical_memory_id)
      );
    case "memory_maintain":
      return (
        hasExactKeys(payload, MEMORY_MAINTAIN_KEYS) &&
        validIdentifier(payload.actor_person_id) &&
        typeof payload.password === "string" &&
        payload.password.length > 0 &&
        payload.password.length <= 1_024 &&
        validIdentifier(payload.canonical_memory_id) &&
        validZonedTimestamp(payload.expected_modified_at) &&
        (payload.action === "update" || payload.action === "tombstone") &&
        ((payload.action === "update" && isPlainRecord(payload.zones)) ||
          (payload.action === "tombstone" && payload.zones === null)) &&
        typeof payload.reason === "string" &&
        payload.reason.trim().length > 0 &&
        new TextEncoder().encode(payload.reason).length <= 4_096
      );
  }
}

function validBusinessSaveMutation(value: unknown): boolean {
  if (
    !isPlainRecord(value) ||
    !hasExactKeys(value, BUSINESS_SAVE_MUTATION_KEYS)
  ) {
    return false;
  }
  return (
    typeof value.dataset === "string" &&
    BUSINESS_MUTATION_DATASETS.has(
      value.dataset as XingshiFormalBusinessMutationDataset,
    ) &&
    validIdentifier(value.action) &&
    validNullableIdentifier(value.record_id) &&
    validNullableIdentifier(value.person_id) &&
    validNullableZonedTimestamp(value.expected_modified_at) &&
    (value.payload === null || isPlainRecord(value.payload)) &&
    validText(value.reason, 1, 512) &&
    Array.isArray(value.source_refs) &&
    value.source_refs.length <= 128 &&
    (isJournalMutationDataset(value.dataset) || value.source_refs.length > 0) &&
    value.source_refs.every(validIdentifier)
  );
}

function isJournalMutationDataset(value: unknown): boolean {
  return (
    value === "weekly_journals" ||
    value === "monthly_journals" ||
    value === "yearly_journals"
  );
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return false;
  }
  try {
    const prototype = Object.getPrototypeOf(value);
    return prototype === Object.prototype || prototype === null;
  } catch {
    return false;
  }
}

function hasExactKeys(
  value: Record<string, unknown>,
  expected: ReadonlyArray<string>,
): boolean {
  const keys = Object.keys(value).sort();
  const expectedKeys = [...expected].sort();
  return (
    keys.length === expectedKeys.length &&
    keys.every((key, index) => key === expectedKeys[index])
  );
}

function validRequestId(value: unknown): value is string {
  return typeof value === "string" && REQUEST_ID_PATTERN.test(value);
}

function validIdentifier(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    new TextEncoder().encode(value).length <= 160 &&
    !hasControlCharacter(value)
  );
}

function validNullableIdentifier(value: unknown): boolean {
  return value === null || validIdentifier(value);
}

function validNullableZonedTimestamp(value: unknown): boolean {
  return value === null || validZonedTimestamp(value);
}

function validPassword(value: unknown): boolean {
  return validText(value, 1, 4_096);
}

function validText(
  value: unknown,
  minimumBytes: number,
  maximumBytes: number,
): boolean {
  return (
    typeof value === "string" &&
    new TextEncoder().encode(value).length >= minimumBytes &&
    new TextEncoder().encode(value).length <= maximumBytes &&
    !value.includes("\0")
  );
}

function validRevision(value: unknown): value is number {
  return Number.isSafeInteger(value) && typeof value === "number" && value > 0;
}

function validZonedTimestamp(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/u.test(
      value,
    ) &&
    Number.isFinite(Date.parse(value))
  );
}

function encodedMessageBytes(value: unknown): number {
  try {
    const encoded = JSON.stringify(value);
    return encoded === undefined
      ? Number.POSITIVE_INFINITY
      : new TextEncoder().encode(encoded).length;
  } catch {
    return Number.POSITIVE_INFINITY;
  }
}

function bridgeRequestLimit(value: unknown): number {
  return isPlainRecord(value) &&
    (value.action === "memory_maintain" || value.action === "business_save")
    ? XINGSHI_FORMAL_BRIDGE_MAINTENANCE_MAX_MESSAGE_BYTES
    : XINGSHI_FORMAL_BRIDGE_MAX_MESSAGE_BYTES;
}

function bridgeResponseLimit(action: XingshiFormalBridgeAction): number {
  return action === "memory_maintenance_target" || action === "memory_maintain" || action === "repair_owner" || action === "repair_confirm"
    ? XINGSHI_FORMAL_BRIDGE_MAINTENANCE_MAX_MESSAGE_BYTES
    : XINGSHI_FORMAL_BRIDGE_MAX_MESSAGE_BYTES;
}

function hasControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

function safeBridgeErrorCode(value: string): string {
  return /^xingshi(?:[._-]formal|[._-]offline_recovery|[._-]migration|[._-]manual|[._-]backup|[._-]repair)[a-z0-9._-]{0,110}$/u.test(
    value,
  )
    ? value
    : "xingshi.formal.bridge.command_failed";
}
