import type {
  ActivityAuthorizationSource,
  ActivityAuthorizedObject,
  ActivityComponentRef,
  ActivityContextEnvelope,
  ActivityContextField,
  ActivityContextFieldSource,
  ActivityContextFieldValue,
  ActivityContextProjection,
  ActivityObjectRef,
  ActivitySurfaceKind,
  ActivitySurfaceRef,
  ActivityWorkspaceRef,
  CommandEnvelope,
  CommandOutcome,
  CommandResponseEnvelope,
  ConfirmationBinding,
  DesktopAutostartChangeRequest,
  DesktopAutostartStatus,
  DesktopAutostartStatusRequest,
  DesktopExitConfirmRequest,
  DesktopExitConfirmResult,
  DesktopExitPlan,
  DesktopExitPlanRequest,
  DesktopExitRequestNotice,
  DesktopExitRequestSource,
  ErrorCategory,
  ErrorEnvelope,
  ErrorSeverity,
  EventEnvelope,
  FieldError,
  IdempotencyContext,
  IdempotencyDecision,
  IdempotencyRecord,
  IdempotencyRecordState,
  IdempotencyResult,
  IdempotencyResultOrigin,
  IdentityAuthPhase,
  IdentityAuthResult,
  IdentityAuthSessionKind,
  IdentityAuthStatus,
  IdentityAuthStatusRequest,
  IdentityBackupConfirmRequest,
  IdentityCreateRequest,
  IdentityImportRequest,
  IdentityLoginRequest,
  IdentityLogoutRequest,
  IdentitySetupState,
  NormalizedAuthorComponentStatus,
  PageEnvelope,
  PageRequest,
  PostgresRuntimeStatusSummary,
  ProcessResourceSummary,
  ProtocolCompatibility,
  ProtocolSupport,
  ProtocolVersion,
  Retryability,
  RevisionedWriteConflict,
  RevisionedWriteConflictKind,
  RevisionedWritePrecondition,
  RevisionedWriteResolution,
  RuntimeMode,
  RuntimeModeCapabilities,
  RuntimeModeChangeOutcome,
  RuntimeModeChangeRequest,
  RuntimeModeChangeResult,
  RuntimeModeStatus,
  RuntimeModeStatusRequest,
  RuntimeServiceState,
  RuntimeSuggestedAction,
  SafeValue,
  SystemActivityReadError,
  SystemActivitySnapshot,
  SystemActivitySource,
  TaskEnvelope,
  TaskProgress,
  TaskState,
  TraceContext,
  WorkbenchTaskActivityCounts,
} from "../../.tmp/yichen-contracts/index.js";

const activitySurfaceKind = "window" satisfies ActivitySurfaceKind;
const activitySurface = {
  kind: activitySurfaceKind,
  surface_id: "window:journal-01",
  title: "Journal",
} satisfies ActivitySurfaceRef;
const activityWorkspace = {
  workspace_id: "workspace-01",
  display_name: "Personal workspace",
} satisfies ActivityWorkspaceRef;
const activityComponent = {
  component_id: "journal.component",
  instance_id: "journal-01",
  view_id: "editor",
} satisfies ActivityComponentRef;
const activityObject = {
  object_type: "journal.entry",
  object_id: "entry-01",
  committed_revision: 3,
} satisfies ActivityObjectRef;
const activityFieldSource = "committed" satisfies ActivityContextFieldSource;
const activityFieldValue = {
  type: "string",
  value: "Committed title",
} satisfies ActivityContextFieldValue;
const activityField = {
  key: "journal.title",
  value: activityFieldValue,
  source: activityFieldSource,
  committed_revision: 3,
} satisfies ActivityContextField;
const activityProjection = {
  schema_version: 1,
  surface: activitySurface,
  workspace: activityWorkspace,
  component: activityComponent,
  selection: activityObject,
  available_capabilities: ["journal.read_summary"],
  fields: [activityField],
} satisfies ActivityContextProjection;
const activityAuthorizationSource =
  "explicit_user" satisfies ActivityAuthorizationSource;
const activityAuthorizedObject = {
  authorization_id: "grant-01",
  object: activityObject,
  source: activityAuthorizationSource,
  allowed_fields: ["journal.body"],
  granted_at_unix_ms: 100,
  expires_at_unix_ms: 200,
} satisfies ActivityAuthorizedObject;
const activityContextEnvelope = {
  projection: activityProjection,
  authorized_objects: [activityAuthorizedObject],
} satisfies ActivityContextEnvelope;
const normalizedAuthorComponentStatus = {
  schema_version: 1,
  component_id: "yichen.journal",
  instance_id: "journal-01",
  instance_revision: 3,
  lifecycle_state: "active",
  status_revision: 2,
  projection: {
    dirty: true,
    title: "Journal",
    word_count: 42,
  },
} satisfies NormalizedAuthorComponentStatus;
const revisionedWritePrecondition = {
  target_type: "journal.entry",
  target_id: "entry-01",
  expected_revision: 3,
} satisfies RevisionedWritePrecondition;
const revisionedWriteConflictKind =
  "unsaved_changes" satisfies RevisionedWriteConflictKind;
const revisionedWriteResolution = "save" satisfies RevisionedWriteResolution;
const revisionedWriteConflict = {
  kind: revisionedWriteConflictKind,
  precondition: revisionedWritePrecondition,
  current_revision: 3,
  resolutions: [revisionedWriteResolution, "discard", "refresh", "cancel"],
} satisfies RevisionedWriteConflict;

const protocolVersion = { major: 0, minor: 1 } satisfies ProtocolVersion;
const protocolCompatibility = "compatible" satisfies ProtocolCompatibility;
const protocolSupport = {
  minimum: protocolVersion,
  current: protocolVersion,
} satisfies ProtocolSupport;
const trace = {
  trace_id: "0123456789abcdef0123456789abcdef",
  span_id: "0123456789abcdef",
} satisfies TraceContext;
const idempotency = {
  key: "0123456789abcdef0123456789abcdef",
  request_fingerprint:
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  scope: "workspace.resource_write",
} satisfies IdempotencyContext;
const idempotencyRecordState = "completed" satisfies IdempotencyRecordState;
const idempotencyRecord = {
  context: idempotency,
  state: idempotencyRecordState,
  created_at_unix_ms: 100,
  expires_at_unix_ms: 200,
} satisfies IdempotencyRecord;
const idempotencyDecisions = {
  execute: true,
  execute_after_expiry: true,
  join_in_flight: true,
  reuse_completed: true,
  reject_fingerprint_mismatch: true,
} satisfies Record<IdempotencyDecision, true>;
const idempotencyResultOrigin = "executed" satisfies IdempotencyResultOrigin;
const idempotencyResult = {
  key: idempotency.key,
  origin: idempotencyResultOrigin,
} satisfies IdempotencyResult;
const identityAuthPhase = "authenticated" satisfies IdentityAuthPhase;
const identityAuthSessionKind =
  "formal_device" satisfies IdentityAuthSessionKind;
const identitySetupState = "ready" satisfies IdentitySetupState;
const identityAuthStatusRequest = {} satisfies IdentityAuthStatusRequest;
const identityCreateRequest = {
  account_name: "person-account",
  display_name: "Person",
  device_name: "Windows device",
  passphrase: "not-a-real-secret",
} satisfies IdentityCreateRequest;
const identityImportRequest = {
  source_package_path: "D:/Import/person.yid",
  account_name: identityCreateRequest.account_name,
  device_name: identityCreateRequest.device_name,
  passphrase: identityCreateRequest.passphrase,
} satisfies IdentityImportRequest;
const identityLoginRequest = {
  account_name: identityCreateRequest.account_name,
  passphrase: identityCreateRequest.passphrase,
} satisfies IdentityLoginRequest;
const identityBackupConfirmRequest = {} satisfies IdentityBackupConfirmRequest;
const identityLogoutRequest = {} satisfies IdentityLogoutRequest;
const identityAuthStatus = {
  phase: identityAuthPhase,
  setup_state: identitySetupState,
  identity_count: 1,
  session_kind: identityAuthSessionKind,
  person_id: "a".repeat(64),
  display_name: identityCreateRequest.display_name,
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
} satisfies IdentityAuthStatus;
const identityAuthResult = {
  status: identityAuthStatus,
  device_created: true,
} satisfies IdentityAuthResult;
const desktopAutostartStatusRequest =
  {} satisfies DesktopAutostartStatusRequest;
const desktopAutostartChangeRequest = {
  enabled: true,
} satisfies DesktopAutostartChangeRequest;
const desktopAutostartStatus = {
  enabled: true,
  launches_in_background: true,
} satisfies DesktopAutostartStatus;
const desktopExitRequestSource = "tray_menu" satisfies DesktopExitRequestSource;
const desktopExitRequestNotice = {
  source: desktopExitRequestSource,
} satisfies DesktopExitRequestNotice;
const activitySource = "beichen" satisfies SystemActivitySource;
const activityReadError = {
  source: activitySource,
  code: "beichen.sidecar_unavailable",
} satisfies SystemActivityReadError;
const workbenchTaskCounts = {
  queued: 1,
  active: 0,
  waiting: 0,
  cancelling: 0,
  finalizing: 0,
} satisfies WorkbenchTaskActivityCounts;
const systemActivitySnapshot = {
  observed_at_unix_ms: 123,
  beichen_running: true,
  beichen_active_requests: 0,
  beichen_pending_requests: 0,
  workbench_running: true,
  workbench_tasks: workbenchTaskCounts,
  workbench_tasks_has_more: false,
  errors: [],
} satisfies SystemActivitySnapshot;
const desktopExitPlanRequest = {} satisfies DesktopExitPlanRequest;
const confirmationBinding = {
  plan_id: "d".repeat(32),
  plan_version: 1,
  target_type: "desktop.application",
  target_id: "yichen-desktop",
  expected_revision: null,
} satisfies ConfirmationBinding;
const desktopExitPlan = {
  confirmation: confirmationBinding,
  created_at_unix_ms: 100,
  expires_at_unix_ms: 200,
  activity: systemActivitySnapshot,
} satisfies DesktopExitPlan;
const desktopExitConfirmRequest = {
  confirmation: desktopExitPlan.confirmation,
} satisfies DesktopExitConfirmRequest;
const desktopExitConfirmResult = {
  accepted: true,
} satisfies DesktopExitConfirmResult;
const category = "authentication" satisfies ErrorCategory;
const retryability = "manual" satisfies Retryability;
const severity = "warning" satisfies ErrorSeverity;
const safeValue = "personal" satisfies SafeValue;
const errorCategories = {
  validation: true,
  authentication: true,
  authorization: true,
  not_found: true,
  conflict: true,
  rate_limited: true,
  temporarily_unavailable: true,
  dependency_unavailable: true,
  integrity: true,
  internal: true,
} satisfies Record<ErrorCategory, true>;
const retryabilities = {
  never: true,
  manual: true,
  automatic: true,
  after_condition: true,
} satisfies Record<Retryability, true>;
const severities = {
  info: true,
  warning: true,
  error: true,
  fatal: true,
} satisfies Record<ErrorSeverity, true>;
const fieldError = {
  path: "display_name",
  code: "validation.too_long",
  message_key: "error.validation.too_long",
} satisfies FieldError;
const error = {
  code: "workspace.session_expired",
  category,
  message_key: "error.workspace.session_expired",
  safe_params: { workspace_type: safeValue },
  retryability,
  severity,
  trace_id: trace.trace_id,
  suggested_actions: ["session.reauthenticate"],
  cause_code: null,
} satisfies ErrorEnvelope;
const validationError = {
  ...error,
  code: "validation.too_long",
  category: "validation",
  message_key: "error.validation.too_long",
  field_errors: [fieldError],
} satisfies ErrorEnvelope;
const conflictError = {
  ...error,
  code: "conflict.revision_mismatch",
  category: "conflict",
  message_key: "error.conflict.revision_mismatch",
  current_revision: 7,
  conflict_summary: { can_retry: true },
} satisfies ErrorEnvelope;

const command = {
  protocol_version: protocolVersion,
  trace,
  command_id: "command-01",
  command: "workspace.open",
  payload: { workspace_id: "workspace-01" },
  idempotency,
} satisfies CommandEnvelope<{ workspace_id: string }>;
const commandOutcome = {
  status: "failed",
  error,
} satisfies CommandOutcome<string>;
const response = {
  protocol_version: protocolVersion,
  trace,
  command_id: command.command_id,
  outcome: commandOutcome,
  idempotency: idempotencyResult,
} satisfies CommandResponseEnvelope<string>;
const event = {
  protocol_version: protocolVersion,
  trace,
  event_id: "event-01",
  event: "workspace.opened",
  sequence: 1,
  emitted_at_unix_ms: 1_782_596_783_000,
  payload: command.payload,
} satisfies EventEnvelope<{ workspace_id: string }>;
const pageRequest = { cursor: "cursor-01", limit: 50 } satisfies PageRequest;
const page = {
  protocol_version: protocolVersion,
  items: [event.payload],
  next_cursor: "cursor-02",
} satisfies PageEnvelope<{ workspace_id: string }>;
const taskState = "running" satisfies TaskState;
const progress = {
  completed_units: 4,
  total_units: 10,
  message_key: "task.resource.scan.running",
} satisfies TaskProgress;
const runtimeState = "healthy" satisfies RuntimeServiceState;
const runtimeMode = "hybrid" satisfies RuntimeMode;
const runtimeModeCapabilities = {
  desktop_workspace: true,
  personal_workspace: true,
  workspace_client: true,
  personal_device_service: true,
  personal_browser: true,
  personal_beichen: true,
  circle_service: true,
  member_registration: true,
  server_forum: true,
  service_gateway: true,
} satisfies RuntimeModeCapabilities;
const runtimeModeStatusRequest = {} satisfies RuntimeModeStatusRequest;
const runtimeModeChangeRequest = {
  mode: runtimeMode,
  expected_revision: 1,
} satisfies RuntimeModeChangeRequest;
const runtimeModeStatus = {
  mode: runtimeMode,
  revision: 2,
  capability_policy: runtimeModeCapabilities,
} satisfies RuntimeModeStatus;
const runtimeModeChangeOutcome = "changed" satisfies RuntimeModeChangeOutcome;
const runtimeModeChangeResult = {
  outcome: runtimeModeChangeOutcome,
  status: runtimeModeStatus,
} satisfies RuntimeModeChangeResult;
const runtimeAction = "none" satisfies RuntimeSuggestedAction;
const runtimeResources = {
  process_count: 3,
  resident_memory_bytes: 64_000_000,
  cpu_usage_milli_percent: 125,
  disk_read_bytes: 1_024,
  disk_written_bytes: 2_048,
} satisfies ProcessResourceSummary;
const postgresRuntimeStatus = {
  state: runtimeState,
  loopback_port: 54_321,
  restart_attempts_in_window: 0,
  restart_in_ms: null,
  diagnostic_code: null,
  suggested_action: runtimeAction,
  resources: runtimeResources,
} satisfies PostgresRuntimeStatusSummary;
const task = {
  protocol_version: protocolVersion,
  trace,
  task_id: "task-01",
  task: "resource.scan",
  state: taskState,
  progress,
  result: null,
  error: null,
} satisfies TaskEnvelope<string>;

export const contractTypecheckFixtures = {
  activityReadError,
  activityContextEnvelope,
  normalizedAuthorComponentStatus,
  revisionedWriteConflict,
  protocolCompatibility,
  protocolSupport,
  idempotencyRecord,
  idempotencyDecisions,
  identityAuthStatusRequest,
  identityBackupConfirmRequest,
  identityCreateRequest,
  identityImportRequest,
  identityLoginRequest,
  identityLogoutRequest,
  identityAuthResult,
  desktopAutostartStatusRequest,
  desktopAutostartChangeRequest,
  desktopAutostartStatus,
  desktopExitRequestNotice,
  desktopExitPlanRequest,
  desktopExitPlan,
  desktopExitConfirmRequest,
  desktopExitConfirmResult,
  command,
  response,
  event,
  pageRequest,
  page,
  task,
  postgresRuntimeStatus,
  runtimeModeStatusRequest,
  runtimeModeChangeRequest,
  runtimeModeChangeResult,
  validationError,
  conflictError,
  errorCategories,
  retryabilities,
  severities,
};
