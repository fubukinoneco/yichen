import type { ConversationSessionSummaryV1 } from "../../../../.tmp/yichen-contracts/index.js";
import { createInteractiveCitationRuntime, type InteractiveCitationRuntime } from "./interactive-citation-runtime.js";
import { createInteractiveOriginalOutputRuntime, type InteractiveOriginalOutputRuntime } from "./interactive-original-output-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import { createWorkbenchPermissionRuntime, permissionModes, type PermissionDefaults } from "./workbench-permissions.js";
import { interactiveAttachmentIds } from "./interactive-attachment-runtime.js";
import { createInteractivePluginRuntime, type InteractivePluginRuntime } from "./interactive-plugin-runtime.js";
import { createProjectPluginRuntime, readProjectPluginMarker, type ProjectPluginMarker, type ProjectPluginRuntime } from "./interactive-project-plugin-runtime.js";
import { llmWorkbenchRuntime, type LlmWorkbenchModelOption } from "./llm-workbench-runtime.js";
import { checkedInteractiveUsage, type InteractiveUsage } from "./interactive-usage.js";
import { checkedInteractiveItem, checkedInteractiveLiveSnapshot, type InteractiveItem, type InteractiveLiveSnapshot } from "./interactive-items.js";
import { checkedInteractiveCompaction, checkedInteractiveContext, checkedInteractiveContextCapacity, type InteractiveCompaction,
  type InteractiveContext, type InteractiveContextCapacity } from "./interactive-context.js";
import { checkedInteractiveQueue, checkedQueuePromotion, createInteractiveQueueRuntime, type InteractiveQueue, type InteractiveQueueRuntime,
  type QueuePromotion } from "./interactive-queue-runtime.js";
import { checkedEmbeddedInteractiveTiming, checkedInteractiveTiming, type InteractiveTimingSegment } from "./interactive-timing.js";
import { createInteractiveInspectorRuntime, type InteractiveInspectorRuntime } from "./interactive-inspector-runtime.js";
import { createInteractivePresentationRuntime, type InteractivePresentationRuntime } from "./interactive-presentation-runtime.js";
import { parseWorkbenchConversationLink } from "./workbench-conversation-link.js";
import { WORKBENCH_SESSION_PIN_LIMIT, workbenchSessionPinKey, type WorkbenchSessionPin } from "./workbench-presentation-storage.js";

export type InteractiveConversationRef = Readonly<{ project_id: string; conversation_id: string }>;
export type InteractiveTurnRef = Readonly<{ turn_id: string; turn_epoch: string }>;
export type InteractiveSummaryBoundary = InteractiveTurnRef & Readonly<{ final_item_id: string }>;
type Request = InteractiveConversationRef & Readonly<{ request_id: string }>;
type TargetedRequest = Request & Readonly<{ expected_turn_id: string; expected_turn_epoch: string }>;
const questionOptionIds = ["a", "b", "c"] as const;
export type InteractiveQuestionOptionId = (typeof questionOptionIds)[number];
export type InteractiveQuestion = Readonly<{ question_id: string; prompt: string;
  options: readonly Readonly<{ option_id: InteractiveQuestionOptionId; label: string }>[] }>;
export type InteractiveQuestionReply = InteractiveTurnRef & Readonly<{
  question_id: string; option_id?: InteractiveQuestionOptionId;
}>;

export type InteractiveTurnCommand =
  | Readonly<{ action: "start"; request: Request & Readonly<{ text: string; model_option_ref: string | null;
      attachment_ids?: readonly string[]; without_plugins?: boolean; question_ui?: true; question_reply?: InteractiveQuestionReply }> }>
  | Readonly<{ action: "queue"; request: Request & Readonly<{ text: string; model_option_ref: string | null;
      attachment_ids?: readonly string[]; question_ui?: true }> }>
  | Readonly<{ action: "context.compact"; request: Request & Readonly<{ model_option_ref: string | null; without_plugins?: boolean }> }>
  | Readonly<{ action: "steer"; request: TargetedRequest & Readonly<{ text: string }> }>
  | Readonly<{ action: "interrupt"; request: TargetedRequest }>;

type Receipt = InteractiveTurnRef & Readonly<{ request_id: string; request_sha256: string }>;
export type InteractiveTurnReceipt = Receipt & (
  | Readonly<{ action: "start"; disposition: "accepted"; text: string; model_option_ref: string; attachment_ids: readonly string[]; without_plugins?: true;
      continuation_of?: InteractiveTurnRef; question_reply?: InteractiveQuestionReply; answer_source?: "beichen" }>
  | Readonly<{ action: "context.compact"; disposition: "accepted"; model_option_ref: string; without_plugins?: true }>
  | Readonly<{ action: "queue"; disposition: "queued" | "accepted"; text: string; model_option_ref: string | null; attachment_ids: readonly string[];
      entry_id?: string; revision?: number }>
  | Readonly<{ action: "steer"; disposition: "queued"; text: string }>
  | Readonly<{ action: "interrupt"; disposition: "accepted" }>
);

const turnStates = [
  "queued", "running", "waiting_model", "waiting_tool", "waiting_approval", "cancelling",
  "completed", "failed", "interrupted", "unknown",
] as const;
const toolStates = ["waiting_approval", "running", "completed", "failed", "denied", "approval_feedback_pending", "unknown"] as const;
const denialReasons = [
  "protected_path", "backup_required", "approval_denied", "approval_expired", "approval_invalidated", "policy_denied", "plugin_policy_denied",
] as const;
const sequenceFailureCodes = {
  skill_pin: "llm.interactive.sequence_skill_unavailable",
  skill_offer: "llm.interactive.sequence_skill_unavailable",
  mcp: "llm.interactive.sequence_catalog_changed",
  browser: "llm.interactive.sequence_catalog_changed",
  engineering: "llm.interactive.sequence_catalog_changed",
  workbench_control: "llm.interactive.sequence_catalog_changed",
} as const;
export type InteractiveSequenceFailureSource = keyof typeof sequenceFailureCodes;
export type InteractiveTurnState = (typeof turnStates)[number];
export type InteractiveToolState = (typeof toolStates)[number];
export type InteractiveDenialReason = (typeof denialReasons)[number];
export type InteractiveMessagePart = InteractiveTurnRef & Readonly<{
  item_id?: string; channel?: InteractiveItem["channel"];
  role: "user" | "assistant"; text: string; message_id: string; part_index: number; complete: boolean; attachmentIds: readonly string[];
}>;
export type InteractiveTool = InteractiveTurnRef & Readonly<{
  effect_id: string; descriptor_ref: string; state: InteractiveToolState;
  reason_code?: InteractiveDenialReason;
  child_agent_uid?: string;
  command_exit_code?: number;
}>;
export type PluginNotice = Readonly<{
  plugin_id: string; plugin_version: string; package_digest: string; hook_id: string; label: string;
}>;
export type InteractiveTurn = InteractiveTurnRef & Readonly<{ state: InteractiveTurnState; code: string | null;
  final_item_id?: string; final_item_ids?: readonly string[]; working_ms?: number; continuable?: true; workbench_question?: InteractiveQuestion;
  sequence_failure_source?: InteractiveSequenceFailureSource }>;

export const interactivePermissionModes = permissionModes;
export type InteractivePermissionMode = (typeof interactivePermissionModes)[number];
export const interactiveProjectDirectoryLimit = 16;
export type InteractiveProjectDirectory = Readonly<{ grant_ref: string; display_path: string | null }>;
export type InteractiveProject = Readonly<{
  project_id: string; title: string; revision: number; created_at_unix_ms: number; updated_at_unix_ms: number; has_directory: boolean;
  parent_project_id: string | null;
  directory_display_path?: string | null;
  directories?: readonly InteractiveProjectDirectory[];
  project_plugin?: ProjectPluginMarker;
  project_plugin_pending?: true;
  capabilities: Readonly<{ create_session: boolean; create_project: boolean; rename: boolean; delete: boolean; set_directories?: boolean;
    inspect_project_plugin?: boolean; manage_project_plugin?: boolean }>;
}>;
export type InteractiveProjectDirectorySelection = Readonly<{ request_id: string }> & (
  | Readonly<{ status: "selected"; directory_selection_ref: string; display_path: string }>
  | Readonly<{ status: "cancelled"; directory_selection_ref: null; display_path: null }>
);
export type InteractiveSession = Readonly<ConversationSessionSummaryV1 & {
  project_id: string; logical_project: boolean; owner_epoch: number; permission_mode: InteractivePermissionMode;
  can_branch?: true;
}>;
type Mutation = Readonly<{ mutation_id: string }>;
export type InteractiveProjectCommand =
  | Readonly<{ action: "create"; request: Mutation & Readonly<{ title: string; parent_project_id?: string | null; directory_selection_ref?: string | null }> }>
  | Readonly<{ action: "rename"; request: Mutation & Readonly<{ project_id: string; expected_revision: number; title: string }> }>
  | Readonly<{ action: "directory.update"; request: Mutation & Readonly<{ project_id: string; expected_revision: number;
    retain_grant_refs: readonly string[]; directory_selection_refs: readonly string[] }> }>
  | Readonly<{ action: "delete"; request: Mutation & Readonly<{ project_id: string; expected_revision: number; confirm_internal_only: true }> }>;
export type InteractiveSessionCommand =
  | Readonly<{ action: "create"; request: Mutation & Readonly<{ project_id: string | null; title: string; permission_mode?: InteractivePermissionMode }> }>
  | Readonly<{ action: "branch"; request: Mutation & Readonly<{ project_id: string | null;
    source: InteractiveSummaryBoundary & InteractiveConversationRef & Readonly<{ owner_epoch: number }> }> }>
  | Readonly<{ action: "rename"; request: Mutation & InteractiveConversationRef & Readonly<{ expected_revision: number; title: string }> }>
  | Readonly<{ action: "policy.update"; request: Mutation & InteractiveConversationRef & Readonly<{ expected_revision: number; expected_owner_epoch: number; permission_mode: InteractivePermissionMode }> }>
  | Readonly<{ action: "delete"; request: Mutation & InteractiveConversationRef & Readonly<{ expected_revision: number; expected_owner_epoch: number }> }>;
export type InteractiveDirectoryOperation = Readonly<{ project: InteractiveProjectCommand } | { session: InteractiveSessionCommand }>;
export type InteractiveDirectoryReceipt = Readonly<{ status: "unknown" }> |
  Readonly<{ status: "committed"; project_id: string; conversation_id: string | null }>;
const reviewDecoderReasons = ["invalid_text", "invalid_completion", "duplicate_field", "invalid_json", "invalid_fields",
  "proof_mismatch", "invalid_decision"] as const;
const reviewFailureReasons = ["model_unavailable", "not_dispatched", "provider_failed", "outcome_unknown",
  "deadline_elapsed", "deadline_outcome_unknown"] as const;
const reviewProviderCodes = ["llm.provider_request_failed", "llm.provider_unreachable", "llm.provider_generation_timeout",
  "llm.provider_context_length_unsupported", "llm.provider_response_too_large", "llm.provider_response_failed",
  "llm.provider_response_incomplete", "llm.provider_response_nonterminal", "llm.provider_response_invalid.content_type",
  "llm.provider_response_invalid.encoding", "llm.provider_response_invalid.json", "llm.provider_response_invalid.no_choices",
  "llm.provider_response_invalid.no_message", "llm.provider_response_invalid.no_output", "llm.provider_response_invalid.status",
  "llm.provider_response_invalid.not_object", "llm.provider_response_invalid.incomplete"] as const;
export type InteractiveApproval = Readonly<{
  approval_id: string; action_sha256: string; permission_revision: string; action: string;
  ref: string | null; mode: "user_approval" | "auto_review"; expires_at_unix_ms: number;
  reason_code?: "review_escalated" | "review_unavailable";
  review_decoder_reason?: (typeof reviewDecoderReasons)[number];
  review_failure_reason?: (typeof reviewFailureReasons)[number];
  review_http_status?: number;
  review_provider_code?: (typeof reviewProviderCodes)[number];
  reviewer_reason?: string;
  turn?: InteractiveTurnRef;
  preview: Readonly<Record<string, unknown>>;
}>;
export const interactiveApprovalTextLimit = 512;
export type InteractiveApprovalChoice = Readonly<{ decision: "approve"; approval_feedback?: string; denial_feedback?: never }>
  | Readonly<{ decision: "deny"; denial_feedback?: string; approval_feedback?: never }>;
export type InteractiveApprovalDecision = InteractiveConversationRef & Pick<InteractiveApproval, "approval_id" | "action_sha256" | "permission_revision"> &
  InteractiveApprovalChoice;
type ApprovalIdentity = Pick<InteractiveApproval, "approval_id" | "action_sha256" | "permission_revision">;
type ApprovalReceipt = ApprovalIdentity & Readonly<{ status: "approved" | "denied" }>;
export type InteractiveApprovalClosure = "expired" | "invalidated" | "stopped";
export type ApprovalSettlement = ApprovalIdentity & Readonly<{
  status: ApprovalReceipt["status"] | InteractiveApprovalClosure | "review_unavailable" | "consumed";
  decision_source?: "beichen";
  reviewer_reason?: string;
  feedback_pending?: true;
}>;

type EventFrame = Readonly<{ sequence: number; eventId: string; inspectorIncomplete?: true }>;
type TimingFrame = Readonly<{ timing?: readonly InteractiveTimingSegment[] }>;
type PluginNoticeFrame = Readonly<{ pluginNotices?: readonly PluginNotice[] }>;
export type InteractiveEvent = EventFrame & (
  | Readonly<{ kind: "turn.command"; payload: InteractiveTurnReceipt }>
  | (Readonly<{ kind: "turn.state"; payload: InteractiveTurn }> & PluginNoticeFrame)
  | Readonly<{ kind: "message"; payload: InteractiveMessagePart }>
  | (Readonly<{ kind: "tool.state"; payload: InteractiveTool }> & PluginNoticeFrame)
  | Readonly<{ kind: "model.usage"; payload: InteractiveUsage }>
  | Readonly<{ kind: "context.state"; payload: InteractiveContext }>
  | Readonly<{ kind: "compaction.state"; payload: InteractiveCompaction }>
  | Readonly<{ kind: "timing.segment"; payload: InteractiveTimingSegment }>
  | Readonly<{ kind: "item.started" | "item.completed"; payload: InteractiveItem }>
  | (Readonly<{ kind: "queue.state"; payload: InteractiveQueue & Readonly<{ activated?: InteractiveTurnRef; promotion?: QueuePromotion }> }> & TimingFrame)
  | (Readonly<{ kind: "approval.requested"; payload: InteractiveApproval }> & TimingFrame)
  | (Readonly<{ kind: "approval.resolved"; payload: ApprovalSettlement }> & TimingFrame)
  | (Readonly<{ kind: "other" }> & TimingFrame)
);
export type InteractiveEventPage = Readonly<{
  events: readonly InteractiveEvent[]; nextSequence: number; hasMore: boolean; tailIncomplete: boolean; retryAfterMs: number | null;
  queue?: InteractiveQueue; live?: InteractiveLiveSnapshot; canContinue?: boolean;
}>;
export type InteractiveHistoryRequest = (
  | Readonly<{ mode: "preview" }>
  | Readonly<{ mode: "before"; sequence: number }>
  | Readonly<{ mode: "current"; receiptIds: readonly string[] }>
  | Readonly<{ mode: "follow"; sequence: number; waitMs: number; afterLiveRevision: number; receiptIds: readonly string[] }>
) & Readonly<{ limit: number }>;
export type InteractiveWindowState = Readonly<{
  activeTurns: readonly InteractiveTurn[]; approvals: readonly InteractiveApproval[];
  terminal?: InteractiveTurn; context?: InteractiveContext; compacting: boolean;
  receipts: ReadonlyMap<string, Readonly<{ receipt: InteractiveTurnReceipt | null; missing: boolean }>>;
}>;
export type InteractiveHistoryPage = Readonly<{ startSequence: number; page: InteractiveEventPage; state?: InteractiveWindowState }>;
export type InteractiveModelOptions = Readonly<{
  default_model_option_ref: string | null;
  options: readonly (LlmWorkbenchModelOption & Readonly<{ capacity?: InteractiveContextCapacity }>)[];
  settings_revision: number;
  catalog_revision: number;
}>;
const agentRoles = ["general", "research", "execution", "vision"] as const;
const agentStates = ["idle", "queued", "running", "waiting", "cancelling", "completed", "failed", "interrupted", "unknown"] as const;
export type InteractiveAgent = Readonly<{
  agent_uid: string; display_name?: string; role: (typeof agentRoles)[number]; state: (typeof agentStates)[number]; turn_id: string | null;
}>;
export type InteractiveAgentPage = Readonly<{
  self: InteractiveAgent; managerUid: string | null; children: readonly InteractiveAgent[];
  peers: readonly InteractiveAgent[]; remaining: number; nextCursor: string | null;
}>;
const sidebarStatuses = ["running", "queued", "waiting_approval", "unconfirmed"] as const;
export type InteractiveSidebarStatus = (typeof sidebarStatuses)[number];
export type InteractiveSessionSidebar = Readonly<{
  catalogGeneration: number;
  activity: readonly (WorkbenchSessionPin & Readonly<{ status: InteractiveSidebarStatus; session: InteractiveSession }>)[];
  projects: readonly InteractiveProject[];
  pinned: readonly InteractiveSession[] | null;
}>;
export type InteractiveConversationRuntime = Readonly<{
  policyDefaults?: () => Promise<PermissionDefaults>;
  plugins?: InteractivePluginRuntime;
  projectPlugins?: ProjectPluginRuntime;
  queue?: InteractiveQueueRuntime;
  inspector?: InteractiveInspectorRuntime;
  presentation?: InteractivePresentationRuntime;
  originalOutputs?: InteractiveOriginalOutputRuntime;
  citations?: InteractiveCitationRuntime;
  selectProjectDirectory: (request: Readonly<{ request_id: string; project_id?: string }>) => Promise<InteractiveProjectDirectorySelection>;
  listProjects: (cursor?: string | null) => Promise<Readonly<{ projects: readonly InteractiveProject[]; nextCursor: string | null }>>;
  listSessions: (cursor?: string | null, projectId?: string | null) => Promise<Readonly<{ sessions: readonly InteractiveSession[]; nextCursor: string | null }>>;
  copySessionLink?: (session: InteractiveSession) => Promise<Readonly<{ link: string; shortId: string }>>;
  resolveSessionLink?: (link: string, workspaceId: string) => Promise<InteractiveSession>;
  readSessionSidebar?: (workspaceId: string, pins: readonly WorkbenchSessionPin[], knownCatalogGeneration?: number) => Promise<InteractiveSessionSidebar>;
  mutateProject: (operation: InteractiveProjectCommand) => Promise<InteractiveProject>;
  mutateSession: (operation: InteractiveSessionCommand) => Promise<InteractiveSession>;
  readDirectoryReceipt?: (operation: InteractiveDirectoryOperation) => Promise<InteractiveDirectoryReceipt>;
  resolveApproval: (operation: InteractiveApprovalDecision) => Promise<ApprovalReceipt>;
  readAgents: (scope: InteractiveConversationRef, cursor?: string | null) => Promise<InteractiveAgentPage>;
  draftModelOptions?: () => Promise<InteractiveModelOptions>;
  modelOptions: (scope: InteractiveConversationRef) => Promise<InteractiveModelOptions>;
  turn: (operation: InteractiveTurnCommand) => Promise<InteractiveTurnReceipt>;
  readCompactionReceipt?: (scope: InteractiveConversationRef, requestId: string) => Promise<InteractiveTurnReceipt | null>;
  readEvents: (scope: InteractiveConversationRef, afterSequence: number, limit?: number, waitMs?: number,
    afterLiveRevision?: number) => Promise<InteractiveEventPage>;
  readHistory?: (scope: InteractiveConversationRef, ownerEpoch: number, request: InteractiveHistoryRequest) => Promise<InteractiveHistoryPage>;
}>;
type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function oneOf<T extends string>(value: unknown, list: readonly T[]): value is T {
  return typeof value === "string" && list.some((item) => item === value);
}
function objectId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
}
function integer(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function modelRef(value: unknown): value is string {
  return typeof value === "string" && value.trim() !== "" && value.length <= 256;
}
export function isOfficialCliModelRef(value: unknown): value is string {
  return typeof value === "string" && /^official-cli:(codex|antigravity|claude_code)$/u.test(value);
}
function digest(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
}
function unconfirmed(): never {
  throw new DesktopRuntimeError("llm.interactive.response_unconfirmed", "");
}

function readAttachmentIds(value: unknown): readonly string[] {
  if (value === undefined) return [];
  if (!interactiveAttachmentIds(value)) return unconfirmed();
  return [...value];
}

function questionText(value: unknown, limit: number): value is string {
  return typeof value === "string" && value.length <= limit * 2 && value.trim() !== "" &&
    [...value].length <= limit && !/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F\uFEFF]/u.test(value);
}

function readQuestion(value: unknown, finalItemId: unknown): InteractiveQuestion | undefined {
  if (!record(value) || !objectId(value.question_id) || value.question_id !== finalItemId || !questionText(value.prompt, 2000) ||
      !Array.isArray(value.options) || value.options.length < 1 || value.options.length > questionOptionIds.length) return undefined;
  const options: Array<InteractiveQuestion["options"][number]> = [];
  for (const [index, option] of value.options.entries()) {
    const optionId = questionOptionIds[index];
    if (optionId === undefined || !record(option) || option.option_id !== optionId || !questionText(option.label, 160)) return undefined;
    options.push({ option_id: optionId, label: option.label });
  }
  return { question_id: value.question_id, prompt: value.prompt, options };
}

function readQuestionReply(value: unknown): InteractiveQuestionReply {
  if (!record(value) || !objectId(value.question_id) || !objectId(value.turn_id) || !objectId(value.turn_epoch) ||
      (value.option_id !== undefined && !oneOf(value.option_id, questionOptionIds))) return unconfirmed();
  return { question_id: value.question_id, turn_id: value.turn_id, turn_epoch: value.turn_epoch,
    ...(value.option_id === undefined ? {} : { option_id: value.option_id }) };
}

function readReceipt(value: unknown): InteractiveTurnReceipt {
  if (!record(value) || !objectId(value.turn_id) || !objectId(value.turn_epoch) ||
    !objectId(value.request_id) || !digest(value.request_sha256)) return unconfirmed();
  const base = { turn_id: value.turn_id, turn_epoch: value.turn_epoch, request_id: value.request_id, request_sha256: value.request_sha256 };
  const attachment_ids = readAttachmentIds(value.attachment_ids);
  if (value.without_plugins !== undefined && (value.without_plugins !== true ||
      (value.action !== "start" && value.action !== "context.compact"))) return unconfirmed();
  const plugins = value.without_plugins === true ? { without_plugins: true as const } : {};
  const previous = value.continuation_of;
  const question = value.question_reply === undefined ? undefined : readQuestionReply(value.question_reply);
  if (question !== undefined && (value.action !== "start" || attachment_ids.length !== 0 || previous !== undefined ||
      question.turn_id === base.turn_id || (question.option_id === undefined ? typeof value.text !== "string" || !value.text.trim()
        : !questionText(value.text, 160)))) return unconfirmed();
  if (previous !== undefined && (value.action !== "start" || !record(previous) || !objectId(previous.turn_id) ||
      !objectId(previous.turn_epoch) || previous.turn_id === base.turn_id)) return unconfirmed();
  if (value.action === "interrupt" && value.disposition === "accepted" && attachment_ids.length === 0) return { ...base, action: "interrupt", disposition: "accepted" };
  if (value.action === "context.compact" && value.disposition === "accepted" && modelRef(value.model_option_ref) &&
      value.text === undefined && attachment_ids.length === 0) {
    return { ...base, action: "context.compact", disposition: "accepted", model_option_ref: value.model_option_ref, ...plugins };
  }
  if (typeof value.text !== "string") return unconfirmed();
  if (value.action === "steer" && value.disposition === "queued" && attachment_ids.length === 0) return { ...base, action: "steer", disposition: "queued", text: value.text };
  if (value.action === "start" && value.disposition === "accepted" && modelRef(value.model_option_ref)) {
    return { ...base, action: "start", disposition: "accepted", text: value.text, model_option_ref: value.model_option_ref, attachment_ids, ...plugins,
      ...(question === undefined ? {} : { question_reply: question,
        ...(value.answer_source === "beichen" ? { answer_source: "beichen" as const } : {}) }),
      ...(record(previous) && objectId(previous.turn_id) && objectId(previous.turn_epoch)
        ? { continuation_of: { turn_id: previous.turn_id, turn_epoch: previous.turn_epoch } } : {}) };
  }
  if (value.action === "queue" && (value.disposition === "queued" || value.disposition === "accepted")) {
    const option = value.model_option_ref ?? null;
    if ((option === null ? value.disposition !== "queued" : !modelRef(option)) ||
        (value.entry_id !== undefined && !objectId(value.entry_id)) ||
        (value.revision !== undefined && (!integer(value.revision) || value.revision < 1)) ||
        ((value.entry_id === undefined) !== (value.revision === undefined))) return unconfirmed();
    return { ...base, action: "queue", disposition: value.disposition, text: value.text, model_option_ref: option as string | null, attachment_ids,
      ...(value.entry_id === undefined ? {} : { entry_id: value.entry_id }),
      ...(value.revision === undefined ? {} : { revision: value.revision }) };
  }
  return unconfirmed();
}

export function checkedInteractiveReceipt(operation: InteractiveTurnCommand, value: unknown): InteractiveTurnReceipt {
  const receipt = readReceipt(value);
  const { request } = operation;
  const sentAttachments = "attachment_ids" in request ? request.attachment_ids ?? [] : [];
  const returnedAttachments = "attachment_ids" in receipt ? receipt.attachment_ids : [];
  const requestedQuestion = "question_reply" in request ? request.question_reply : undefined;
  const returnedQuestion = "question_reply" in receipt ? receipt.question_reply : undefined;
  if (receipt.action !== operation.action || receipt.request_id !== request.request_id ||
    (("without_plugins" in request && request.without_plugins === true) !== ("without_plugins" in receipt && receipt.without_plugins === true)) ||
    (requestedQuestion?.question_id !== returnedQuestion?.question_id || requestedQuestion?.turn_id !== returnedQuestion?.turn_id ||
      requestedQuestion?.turn_epoch !== returnedQuestion?.turn_epoch || requestedQuestion?.option_id !== returnedQuestion?.option_id) ||
    ("text" in request && (requestedQuestion?.option_id === undefined
      ? (!("text" in receipt) || receipt.text !== request.text) : request.text !== "")) ||
    ("expected_turn_id" in request && (receipt.turn_id !== request.expected_turn_id || receipt.turn_epoch !== request.expected_turn_epoch)) ||
    (sentAttachments.length !== returnedAttachments.length || sentAttachments.some((id, index) => id !== returnedAttachments[index])) ||
    ("model_option_ref" in request && request.model_option_ref !== null &&
      (!("model_option_ref" in receipt) || receipt.model_option_ref !== request.model_option_ref))) return unconfirmed();
  return receipt;
}

function readPluginNoticeFrame(value: unknown): PluginNoticeFrame {
  if (!Array.isArray(value) || value.length === 0 || value.length > 4) return {};
  const id = (text: unknown): text is string => typeof text === "string" && /^[a-z][a-z0-9_.-]{0,127}$/u.test(text);
  const notices = new Map<string, PluginNotice>();
  for (const item of value) {
    if (!record(item) || Object.keys(item).length !== 5 || !id(item.plugin_id) || !id(item.hook_id) ||
      typeof item.plugin_version !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$/u.test(item.plugin_version) ||
      typeof item.package_digest !== "string" || !/^[a-f0-9]{64}$/u.test(item.package_digest) ||
      typeof item.label !== "string" || !item.label.trim() || [...item.label].length > 160 || /[<>\p{C}]/u.test(item.label) ||
      new TextEncoder().encode(item.label).byteLength > 512) continue;
    const { plugin_id, plugin_version, package_digest, hook_id, label } = item;
    notices.set(`${plugin_id}/${hook_id}`, { plugin_id, plugin_version, package_digest, hook_id, label });
  }
  return notices.size === 0 ? {} : { pluginNotices: [...notices.values()] };
}

const incompleteInspector = { inspectorIncomplete: true } as const;

function readInspectorFact<T>(invalidCode: string, read: () => T): T | undefined {
  try { return read(); }
  catch (cause) {
    if (!(cause instanceof DesktopRuntimeError) || cause.code !== invalidCode) throw cause;
    return undefined;
  }
}

function readTimingFrame(value: unknown, kind: Parameters<typeof checkedEmbeddedInteractiveTiming>[1]): TimingFrame &
  Pick<EventFrame, "inspectorIncomplete"> {
  if (value === undefined) return {};
  const timing = readInspectorFact("llm.interactive.timing_invalid", () => checkedEmbeddedInteractiveTiming(value, kind));
  return timing === undefined ? incompleteInspector : { timing };
}

function readEvent(value: unknown, sequence: number): InteractiveEvent {
  if (!record(value) || value.version !== 1 || value.sequence !== sequence || !objectId(value.event_id) ||
    typeof value.kind !== "string" || !record(value.payload)) return unconfirmed();
  const frame = { sequence, eventId: value.event_id };
  const payload = value.payload;
  if (value.kind === "item.started" || value.kind === "item.completed") return { ...frame, kind: value.kind,
    payload: checkedInteractiveItem(payload, value.kind === "item.started" ? "started" : "completed") };
  // Retain the verified cursor even if an optional inspector observation cannot be read.
  const unavailable = { ...frame, ...incompleteInspector, kind: "other" } as const;
  if (value.kind === "model.usage") {
    const usage = readInspectorFact("llm.interactive.usage_invalid", () => checkedInteractiveUsage(payload));
    return usage === undefined ? unavailable : { ...frame, kind: value.kind, payload: usage };
  }
  if (value.kind === "context.state") {
    const context = readInspectorFact("llm.interactive.context_unconfirmed", () => checkedInteractiveContext(payload));
    return context === undefined ? unavailable : { ...frame, kind: value.kind, payload: context };
  }
  if (value.kind === "compaction.state") return { ...frame, kind: "compaction.state", payload: checkedInteractiveCompaction(payload) };
  if (value.kind === "timing.segment") {
    // The owner preserves the sequence of a redacted child segment with an empty payload.
    if (Object.keys(payload).length === 0) return { ...frame, kind: "other" };
    const timing = readInspectorFact("llm.interactive.timing_invalid", () => checkedInteractiveTiming(payload));
    return timing === undefined ? unavailable : { ...frame, kind: value.kind, payload: timing };
  }
  if (value.kind === "queue.state") {
    const queue = checkedInteractiveQueue(payload);
    const { activated } = payload;
    const embedded = readTimingFrame(payload.timing, value.kind);
    if (payload.promotion !== undefined) {
      if (activated !== undefined) return unconfirmed();
      const promotion = checkedQueuePromotion(payload.promotion);
      if (queue.entries.some((entry) => entry.entry_id === promotion.entry_id)) return unconfirmed();
      return { ...frame, ...embedded, kind: "queue.state", payload: { ...queue, promotion } };
    }
    if (activated === undefined) return { ...frame, ...embedded, kind: "queue.state", payload: queue };
    if (!record(activated) || !objectId(activated.turn_id) || !objectId(activated.turn_epoch)) return unconfirmed();
    return { ...frame, ...embedded, kind: "queue.state", payload: { ...queue, activated: { turn_id: activated.turn_id, turn_epoch: activated.turn_epoch } } };
  }
  if (value.kind === "turn.command") return { ...frame, kind: "turn.command", payload: readReceipt(payload) };
  if (value.kind === "approval.requested" || value.kind === "approval.resolved") {
    const embedded = readTimingFrame(payload.timing, value.kind);
    if (value.kind === "approval.requested") return { ...frame, ...embedded, kind: value.kind, payload: readApproval(payload) };
    return { ...frame, ...embedded, kind: value.kind, payload: readApprovalSettlement(payload) };
  }
  if (value.kind === "effect.state") return { ...frame, kind: "other", ...readTimingFrame(payload.timing, value.kind) };
  if (!oneOf(value.kind, ["turn.state", "message", "tool.state"] as const)) return { ...frame, kind: "other" };
  if (!objectId(payload.turn_id) || !objectId(payload.turn_epoch)) return unconfirmed();
  const turn = { turn_id: payload.turn_id, turn_epoch: payload.turn_epoch };
  if (value.kind === "turn.state") {
    if (!oneOf(payload.state, turnStates) || (payload.code != null && typeof payload.code !== "string")) return unconfirmed();
    if ((payload.final_item_id !== undefined && (!objectId(payload.final_item_id) || payload.state !== "completed" || payload.code != null)) ||
        (payload.working_ms !== undefined && (!integer(payload.working_ms) || payload.working_ms < 0 ||
          !oneOf(payload.state, ["completed", "failed", "interrupted", "unknown"] as const))) ||
        (payload.continuable !== undefined && (payload.continuable !== true || payload.state !== "failed"))) return unconfirmed();
    const finals = payload.final_item_ids;
    if (finals !== undefined && (!Array.isArray(finals) || finals.length < 2 || finals.length > 128 ||
        !finals.every(objectId) || new Set(finals).size !== finals.length || finals.at(-1) !== payload.final_item_id)) return unconfirmed();
    const notices = oneOf(payload.state, ["completed", "failed", "interrupted"] as const) ? readPluginNoticeFrame(payload.plugin_notices) : {};
    const question = payload.state === "completed" ? readQuestion(payload.workbench_question, payload.final_item_id) : undefined;
    const source = payload.sequence_failure_source;
    const sequenceFailure = payload.state === "failed" && typeof source === "string" &&
      Object.hasOwn(sequenceFailureCodes, source) && sequenceFailureCodes[source as InteractiveSequenceFailureSource] === payload.code
      ? source as InteractiveSequenceFailureSource : undefined;
    return { ...frame, ...notices, kind: "turn.state", payload: { ...turn, state: payload.state, code: payload.code ?? null,
      ...(payload.final_item_id === undefined ? {} : { final_item_id: payload.final_item_id }),
      ...(finals === undefined ? {} : { final_item_ids: finals }),
      ...(payload.working_ms === undefined ? {} : { working_ms: payload.working_ms }),
      ...(sequenceFailure === undefined ? {} : { sequence_failure_source: sequenceFailure }),
      ...(question === undefined ? {} : { workbench_question: question }),
      ...(payload.continuable === true ? { continuable: true as const } : {}) } };
  }
  if (value.kind === "message") {
    if ((payload.item_id !== undefined && !objectId(payload.item_id)) ||
        (payload.channel !== undefined && (payload.role !== "assistant" || !oneOf(payload.channel, ["commentary", "partial_answer", "final_answer"] as const)))) return unconfirmed();
    if (!oneOf(payload.role, ["user", "assistant"] as const) || typeof payload.text !== "string" ||
      !objectId(payload.message_id) || !integer(payload.part_index) || typeof payload.complete !== "boolean") return unconfirmed();
    const attachmentIds = readAttachmentIds(payload.attachment_ids);
    if (attachmentIds.length > 0 && (payload.role !== "user" || payload.part_index !== 0)) return unconfirmed();
    return { ...frame, kind: "message", payload: { ...turn, role: payload.role, text: payload.text, message_id: payload.message_id,
      ...(payload.item_id === undefined ? {} : { item_id: payload.item_id }),
      ...(payload.channel === undefined ? {} : { channel: payload.channel }),
      part_index: payload.part_index, complete: payload.complete, attachmentIds } };
  }
  if (!objectId(payload.effect_id) || (payload.call_id !== undefined && payload.call_id !== payload.effect_id) ||
      !modelRef(payload.descriptor_ref) || !oneOf(payload.state, toolStates) ||
      (payload.reason_code !== undefined && (payload.state !== "denied" || !oneOf(payload.reason_code, denialReasons))) ||
      (payload.child_agent_uid !== undefined && (payload.state !== "completed" ||
        payload.descriptor_ref !== "workbench.common.conversation-agent.v1" ||
        !objectId(payload.child_agent_uid))) ||
      (payload.command_exit_code !== undefined && (payload.state !== "completed" ||
        !["workbench.common.conversation-engineering.run-command.v1", "workbench.common.conversation-engineering.run-unsandboxed-command.v1"].includes(payload.descriptor_ref) ||
        typeof payload.command_exit_code !== "number" || !Number.isInteger(payload.command_exit_code) ||
        payload.command_exit_code < -(2 ** 31) || payload.command_exit_code > 2 ** 32 - 1))) return unconfirmed();
  const notices = oneOf(payload.state, ["completed", "failed"] as const) ? readPluginNoticeFrame(payload.plugin_notices) : {};
  return { ...frame, ...notices, kind: "tool.state", payload: { ...turn, effect_id: payload.effect_id, descriptor_ref: payload.descriptor_ref, state: payload.state,
    ...(payload.reason_code === undefined ? {} : { reason_code: payload.reason_code }),
    ...(payload.child_agent_uid === undefined ? {} : { child_agent_uid: payload.child_agent_uid }),
    ...(payload.command_exit_code === undefined ? {} : { command_exit_code: payload.command_exit_code }) } };
}

export function checkedInteractiveEventPage(value: unknown, afterSequence: number, limit: number): InteractiveEventPage {
  if (!record(value) || !Array.isArray(value.events) || value.events.length > limit ||
    !integer(value.next_sequence) || value.next_sequence !== afterSequence + value.events.length ||
    typeof value.has_more !== "boolean" || typeof value.tail_incomplete !== "boolean" ||
    (value.has_more && value.events.length === 0) || (value.retry_after_ms !== undefined && !integer(value.retry_after_ms)) ||
    (value.can_continue !== undefined && typeof value.can_continue !== "boolean")) return unconfirmed();
  const events = value.events.map((event, offset) => readEvent(event, afterSequence + offset + 1));
  if (new Set(events.map((event) => event.eventId)).size !== events.length) return unconfirmed();
  return { events, nextSequence: value.next_sequence, hasMore: value.has_more, tailIncomplete: value.tail_incomplete,
    ...(value.can_continue === undefined ? {} : { canContinue: value.can_continue }),
    ...(value.queue === undefined ? {} : { queue: checkedInteractiveQueue(value.queue) }),
    ...(value.live_revision === undefined && value.live_items === undefined ? {} : { live: checkedInteractiveLiveSnapshot(value.live_revision, value.live_items, value.design_preview) }),
    retryAfterMs: value.retry_after_ms === undefined ? null : Math.max(250, Math.min(1_000, value.retry_after_ms)) };
}

function checkedInteractiveHistoryPage(value: unknown, request: InteractiveHistoryRequest): InteractiveHistoryPage {
  if (!record(value) || !Array.isArray(value.events) || !integer(value.next_sequence)) return unconfirmed();
  const startSequence = value.next_sequence - value.events.length;
  if (startSequence < 0 || (request.mode === "follow" && request.sequence !== startSequence) ||
    (request.mode === "before" && request.sequence - 1 !== value.next_sequence) ||
    (request.mode !== "follow" && (value.has_more !== false || (value.events.length === 0 && startSequence !== 0)))) return unconfirmed();
  const page = checkedInteractiveEventPage(value, startSequence, request.limit);
  if (request.mode === "preview" || request.mode === "before" || page.hasMore || page.tailIncomplete) {
    if (value.window_state !== undefined) return unconfirmed();
    return { startSequence, page };
  }
  const state = value.window_state;
  if (!record(state) || !Array.isArray(state.active_turns) || state.active_turns.length > 101 ||
    !Array.isArray(state.approvals) || state.approvals.length > 32 || typeof state.compacting !== "boolean" ||
    !Array.isArray(state.receipts) || state.receipts.length !== request.receiptIds.length) return unconfirmed();
  const turns = new Set<string>();
  const activeTurns: InteractiveTurn[] = state.active_turns.map((raw) => {
    if (!record(raw) || !objectId(raw.turn_id) || !objectId(raw.turn_epoch) || !oneOf(raw.state,
      ["queued", "running", "waiting_model", "waiting_tool", "waiting_approval", "cancelling"] as const) ||
      turns.has(raw.turn_id)) return unconfirmed();
    turns.add(raw.turn_id);
    return { turn_id: raw.turn_id, turn_epoch: raw.turn_epoch, state: raw.state, code: null };
  });
  function fact(raw: unknown) {
    if (!record(raw) || !integer(raw.sequence) || raw.sequence === 0 || raw.sequence > page.nextSequence) return unconfirmed();
    return readEvent(raw, raw.sequence);
  }
  const ids = new Set<string>();
  const approvals = state.approvals.map((raw) => {
    const event = fact(raw);
    if (event.kind !== "approval.requested" || ids.has(event.payload.approval_id)) return unconfirmed();
    ids.add(event.payload.approval_id);
    return event.payload;
  });
  const terminal = state.terminal === null ? undefined : fact(state.terminal);
  const context = state.context === null ? undefined : fact(state.context);
  if ((terminal !== undefined && (terminal.kind !== "turn.state" ||
      !oneOf(terminal.payload.state, ["completed", "failed", "interrupted", "unknown"] as const))) ||
    (context !== undefined && context.kind !== "context.state" && context.inspectorIncomplete !== true)) return unconfirmed();
  const receipts = new Map<string, Readonly<{ receipt: InteractiveTurnReceipt | null; missing: boolean }>>();
  for (const [i, raw] of state.receipts.entries()) {
    if (!record(raw) || !objectId(raw.request_id) || raw.request_id !== request.receiptIds[i] ||
      typeof raw.missing !== "boolean" || (raw.missing && raw.receipt !== null)) return unconfirmed();
    const receipt = raw.receipt === null ? null : readReceipt(raw.receipt);
    if (receipt !== null && receipt.request_id !== raw.request_id) return unconfirmed();
    receipts.set(raw.request_id, { receipt, missing: raw.missing });
  }
  return { startSequence, page, state: { activeTurns, approvals, compacting: state.compacting, receipts,
    ...(terminal === undefined ? {} : { terminal: terminal.payload }),
    ...(context?.kind === "context.state" ? { context: context.payload } : {}) } };
}

export const INTERACTIVE_TITLE_LIMIT = 128;
export function validInteractiveTitle(title: string): boolean {
  const value = title.trim();
  return value !== "" && !value.includes("\0") && Array.from(value).length <= INTERACTIVE_TITLE_LIMIT;
}

function option(value: unknown): value is LlmWorkbenchModelOption {
  const stringList = (items: unknown): boolean => Array.isArray(items) && items.every((item) => typeof item === "string");
  return record(value) && modelRef(value.model_option_ref) && typeof value.display_name === "string" &&
    stringList(value.operations) && stringList(value.capabilities) && typeof value.enabled === "boolean" &&
    typeof value.selectable === "boolean" && oneOf(value.health, ["healthy", "degraded", "unknown", "unavailable"] as const);
}

function readModelOptions(value: unknown): InteractiveModelOptions {
  if (!record(value) || (value.default_model_option_ref !== null && !modelRef(value.default_model_option_ref)) ||
    !Array.isArray(value.options) || !value.options.every(option) || !integer(value.settings_revision) || !integer(value.catalog_revision)) return unconfirmed();
  const options = value.options.map((row) => {
    const capacity = checkedInteractiveContextCapacity(row as LlmWorkbenchModelOption & Record<string, unknown>);
    const { model_option_ref, display_name, operations, capabilities, enabled, health, selectable } = row;
    return { model_option_ref, display_name, operations, capabilities, enabled, health, selectable, ...(capacity ? { capacity } : {}) };
  });
  return { default_model_option_ref: value.default_model_option_ref, options,
    settings_revision: value.settings_revision, catalog_revision: value.catalog_revision };
}

function readDraftModelOptions(value: unknown): InteractiveModelOptions {
  if (!record(value) || value.schema_version !== "2.0" || value.operation !== "llm.control.snapshot.result" || !record(value.settings)) return unconfirmed();
  if (value.model_settings === null && value.model_options === null) {
    throw new DesktopRuntimeError("llm.interactive.scope_denied", "");
  }
  if (!record(value.model_settings) || !record(value.model_options) ||
    value.model_options.settings_revision !== value.settings.settings_revision) return unconfirmed();
  return readModelOptions({
    ...value.model_options, default_model_option_ref: value.model_settings.default_main_model_ref,
  });
}

function readProject(value: unknown, nativeProjectPlugins: boolean): InteractiveProject {
  if (!record(value) || !objectId(value.project_id) || typeof value.title !== "string" || !integer(value.revision) ||
    !integer(value.created_at_unix_ms) || !integer(value.updated_at_unix_ms) || typeof value.has_directory !== "boolean" ||
    (value.parent_project_id !== null && (!objectId(value.parent_project_id) || value.parent_project_id === value.project_id)) ||
    (value.directory_display_path != null && !displayPath(value.directory_display_path)) ||
    !record(value.capabilities) || typeof value.capabilities.create_session !== "boolean" || typeof value.capabilities.rename !== "boolean" ||
    typeof value.capabilities.create_project !== "boolean" || (value.parent_project_id !== null && value.capabilities.create_project) ||
    typeof value.capabilities.delete !== "boolean" ||
    (value.capabilities.set_directories !== undefined && typeof value.capabilities.set_directories !== "boolean")) return unconfirmed();
  const directories = value.directories === undefined ? undefined : readProjectDirectories(value.directories);
  if ((value.capabilities.set_directories || directories?.length) && (directories === undefined ||
    (directories.length > 0) !== value.has_directory ||
    (directories[0]?.display_path ?? null) !== (value.directory_display_path ?? null))) return unconfirmed();
  const manageProjectPlugin = nativeProjectPlugins && value.parent_project_id === null && value.capabilities.manage_project_plugin === true;
  const inspectProjectPlugin = manageProjectPlugin || nativeProjectPlugins && value.parent_project_id === null && value.capabilities.inspect_project_plugin === true;
  const projectPlugin = inspectProjectPlugin && value.project_plugin != null ? readProjectPluginMarker(value.project_plugin) : undefined;
  return { project_id: value.project_id, title: value.title, revision: value.revision, created_at_unix_ms: value.created_at_unix_ms,
    updated_at_unix_ms: value.updated_at_unix_ms, has_directory: value.has_directory, parent_project_id: value.parent_project_id,
    ...(value.directory_display_path === undefined ? {} : { directory_display_path: value.directory_display_path }),
    ...(directories === undefined ? {} : { directories }),
    ...(projectPlugin === undefined ? {} : { project_plugin: projectPlugin }),
    ...(inspectProjectPlugin && value.project_plugin_pending === true ? { project_plugin_pending: true } : {}),
    capabilities: { create_session: value.capabilities.create_session, create_project: value.capabilities.create_project,
      rename: value.capabilities.rename, delete: value.capabilities.delete,
      ...(inspectProjectPlugin ? { inspect_project_plugin: true } : {}),
      ...(manageProjectPlugin ? { manage_project_plugin: true } : {}),
      ...(value.capabilities.set_directories === undefined ? {} : { set_directories: value.capabilities.set_directories }) } };
}

function readProjectDirectories(value: unknown): readonly InteractiveProjectDirectory[] {
  if (!Array.isArray(value) || value.length > interactiveProjectDirectoryLimit) return unconfirmed();
  const seen = new Set<string>();
  return value.map((entry) => {
    if (!record(entry) || !objectId(entry.grant_ref) || seen.has(entry.grant_ref) ||
      (entry.display_path !== null && !displayPath(entry.display_path))) return unconfirmed();
    seen.add(entry.grant_ref);
    return { grant_ref: entry.grant_ref, display_path: entry.display_path };
  });
}

function displayPath(value: unknown): value is string {
  return typeof value === "string" && value.trim() !== "" && !value.includes("\0");
}

export function readSession(value: unknown): InteractiveSession {
  if (!record(value) || !objectId(value.project_id) || typeof value.logical_project !== "boolean" || !integer(value.owner_epoch) ||
    !oneOf(value.permission_mode, interactivePermissionModes) || typeof value.title !== "string" || !integer(value.revision) ||
    !integer(value.created_at_unix_ms) || !integer(value.updated_at_unix_ms) || !oneOf(value.state, ["open", "closed"] as const) ||
    (value.can_branch !== undefined && (value.can_branch !== true || value.state !== "open")) ||
    !record(value.session) || value.session.authority !== "workbench" || !objectId(value.session.conversation_id) ||
    typeof value.session.source_workspace_id !== "string" || !value.session.source_workspace_id ||
    !record(value.target) || value.target.kind !== "workbench" || !record(value.capabilities) ||
    typeof value.capabilities.rename !== "boolean" || typeof value.capabilities.close !== "boolean" || typeof value.capabilities.send !== "boolean") return unconfirmed();
  return { project_id: value.project_id, logical_project: value.logical_project, owner_epoch: value.owner_epoch, permission_mode: value.permission_mode,
    ...(value.can_branch === true ? { can_branch: true } : {}),
    title: value.title, revision: value.revision, created_at_unix_ms: value.created_at_unix_ms, updated_at_unix_ms: value.updated_at_unix_ms, state: value.state,
    session: { authority: "workbench", source_workspace_id: value.session.source_workspace_id, conversation_id: value.session.conversation_id },
    target: { kind: "workbench" }, capabilities: { rename: value.capabilities.rename, close: value.capabilities.close, send: value.capabilities.send } };
}

function readApproval(value: unknown): InteractiveApproval {
  if (!record(value) || !objectId(value.approval_id) || !digest(value.action_sha256) || !digest(value.permission_revision) ||
    typeof value.action !== "string" || (value.ref !== null && typeof value.ref !== "string") ||
    !oneOf(value.mode, ["user_approval", "auto_review"] as const) || !integer(value.expires_at_unix_ms) || !record(value.preview) ||
    ((value.turn_id !== undefined || value.turn_epoch !== undefined) && (!objectId(value.turn_id) || !objectId(value.turn_epoch))) ||
    (value.reason_code !== undefined && (value.mode !== "user_approval" ||
      !oneOf(value.reason_code, ["review_escalated", "review_unavailable"] as const)))) return unconfirmed();
  const unavailable = value.reason_code === "review_unavailable";
  const providerFailed = unavailable && value.review_failure_reason === "provider_failed";
  const explanation = value.reason_code === "review_escalated" ? readReviewerReason(value.reviewer_reason) : undefined;
  return { approval_id: value.approval_id, action_sha256: value.action_sha256, permission_revision: value.permission_revision,
    action: value.action, ref: value.ref, mode: value.mode, expires_at_unix_ms: value.expires_at_unix_ms, preview: value.preview,
    ...(typeof value.turn_id === "string" && typeof value.turn_epoch === "string"
      ? { turn: { turn_id: value.turn_id, turn_epoch: value.turn_epoch } } : {}),
    ...(value.reason_code === undefined ? {} : { reason_code: value.reason_code }),
    ...(explanation === undefined ? {} : { reviewer_reason: explanation }),
    ...(unavailable && oneOf(value.review_decoder_reason, reviewDecoderReasons)
      ? { review_decoder_reason: value.review_decoder_reason } : {}),
    ...(unavailable && oneOf(value.review_failure_reason, reviewFailureReasons)
      ? { review_failure_reason: value.review_failure_reason } : {}),
    ...(providerFailed && integer(value.review_http_status) && value.review_http_status >= 400 && value.review_http_status <= 599
      ? { review_http_status: value.review_http_status } : {}),
    ...(providerFailed && oneOf(value.review_provider_code, reviewProviderCodes)
      ? { review_provider_code: value.review_provider_code } : {}) };
}

function readReviewerReason(value: unknown): string | undefined {
  return typeof value === "string" && [...value].length <= interactiveApprovalTextLimit &&
    !/[\u0000-\u0008\u000B-\u001F\u007F]/u.test(value) ? value.trim() || undefined : undefined;
}

function readApprovalSettlement(value: unknown): ApprovalSettlement {
  if (!record(value) || !objectId(value.approval_id) || !digest(value.action_sha256) || !digest(value.permission_revision) ||
    !oneOf(value.status, ["approved", "denied", "expired", "invalidated", "review_unavailable", "consumed"] as const)) return unconfirmed();
  const status = value.status === "invalidated" && value.reason_code === "approval_stopped" ? "stopped" : value.status;
  const explanation = status === "approved" ? readReviewerReason(value.reviewer_reason) : undefined;
  return { approval_id: value.approval_id, action_sha256: value.action_sha256, permission_revision: value.permission_revision, status,
    ...((status === "approved" || status === "denied") && value.decision_source === "beichen" ? { decision_source: "beichen" as const } : {}),
    ...(explanation === undefined ? {} : { reviewer_reason: explanation }),
    ...(status === "approved" && value.feedback_pending === true ? { feedback_pending: true as const } : {}) };
}

export function interactiveScopeOf(session: InteractiveSession): InteractiveConversationRef {
  return { project_id: session.project_id, conversation_id: session.session.conversation_id };
}

export function interactiveSidebarTarget(session: InteractiveSession): WorkbenchSessionPin {
  return { ...interactiveScopeOf(session), owner_epoch: session.owner_epoch };
}

function readSessionSidebar(value: unknown, workspaceId: string, pins: readonly WorkbenchSessionPin[], known?: number): InteractiveSessionSidebar {
  if (!record(value) || value.workspace_id !== workspaceId || !integer(value.catalog_generation) || !Array.isArray(value.activity) ||
    !Array.isArray(value.projects) || value.projects.length > 2 * value.activity.length) return unconfirmed();
  const activityKeys = new Set<string>();
  const activity = value.activity.map((entry) => {
    if (!record(entry) || !objectId(entry.project_id) || !objectId(entry.conversation_id) || !integer(entry.owner_epoch) ||
      !oneOf(entry.status, sidebarStatuses)) return unconfirmed();
    const ref = { project_id: entry.project_id, conversation_id: entry.conversation_id, owner_epoch: entry.owner_epoch };
    const key = workbenchSessionPinKey(ref);
    const session = readSession(entry.session);
    if (activityKeys.has(key) || session.state !== "open" || session.session.source_workspace_id !== workspaceId ||
      workbenchSessionPinKey(interactiveSidebarTarget(session)) !== key) return unconfirmed();
    activityKeys.add(key);
    return { ...ref, status: entry.status, session };
  });
  const projects = value.projects.map((entry) => readProject(entry, true));
  const projectedIds = new Set(activity.filter((row) => !row.session.logical_project).map((row) => row.project_id));
  for (const project of projects) if (projectedIds.has(project.project_id) && project.parent_project_id !== null) projectedIds.add(project.parent_project_id);
  const activeProjects = new Set<string>();
  for (const project of projects) {
    if (!projectedIds.has(project.project_id) || activeProjects.has(project.project_id)) return unconfirmed();
    activeProjects.add(project.project_id);
  }
  if (value.catalog_generation === known && value.pinned === null) return { catalogGeneration: known, activity, projects, pinned: null };
  if (!Array.isArray(value.pinned) || value.pinned.length > pins.length) return unconfirmed();
  const requested = new Set(pins.map(workbenchSessionPinKey));
  const pinned = value.pinned.map((entry) => {
    const session = readSession(entry);
    if (session.state !== "open" || session.session.source_workspace_id !== workspaceId ||
      !requested.delete(workbenchSessionPinKey(interactiveSidebarTarget(session)))) return unconfirmed();
    return session;
  });
  return { catalogGeneration: value.catalog_generation, activity, projects, pinned };
}

function readAgent(value: unknown): InteractiveAgent {
  if (!record(value) || !objectId(value.agent_uid) || !oneOf(value.role, agentRoles) || !oneOf(value.state, agentStates) ||
    (value.turn_id !== null && !objectId(value.turn_id)) ||
    (value.display_name !== undefined && (typeof value.display_name !== "string" || !value.display_name.trim() ||
      value.display_name.length > 160 || /[\u0000-\u001f\u007f-\u009f]/u.test(value.display_name)))) return unconfirmed();
  return { agent_uid: value.agent_uid, role: value.role, state: value.state, turn_id: value.turn_id,
    ...(value.display_name === undefined ? {} : { display_name: value.display_name }) };
}

export function createInteractiveConversationRuntime(invoke: Invoke, { nativeMcp = false, nativeOriginalOutputs = false, nativeCitations = false, nativeProjectPlugins = false, nativePresentation = false, nativeSessionSidebar = false, nativeHistory = false, nativeSessionLinks = false, nativeCliModelOptions = false, readControlSnapshot }:
  Readonly<{ nativeMcp?: boolean; nativeOriginalOutputs?: boolean; nativeCitations?: boolean; nativeProjectPlugins?: boolean; nativePresentation?: boolean; nativeSessionSidebar?: boolean; nativeHistory?: boolean; nativeSessionLinks?: boolean; nativeCliModelOptions?: boolean; readControlSnapshot?: () => Promise<unknown> }> = {}): InteractiveConversationRuntime {
  const framework = (resource: "project" | "session" | "approval" | "agent", action: string, request: unknown) =>
    invoke(`conversation_framework_${resource}_${action.replaceAll(".", "_")}`, `conversation.framework.${resource}.${action}`, request);
  return {
    plugins: createInteractivePluginRuntime(invoke, { nativeMcp }),
    ...(nativeProjectPlugins ? { projectPlugins: createProjectPluginRuntime(invoke) } : {}),
    queue: createInteractiveQueueRuntime(invoke),
    inspector: createInteractiveInspectorRuntime(invoke),
    ...(nativeHistory ? { async readHistory(scope: InteractiveConversationRef, ownerEpoch: number, request: InteractiveHistoryRequest) {
      const response = await framework("session", "history.read", { ...scope, owner_epoch: ownerEpoch, mode: request.mode, limit: request.limit,
        ...("sequence" in request ? { sequence: request.sequence } : {}),
        ...(request.mode === "follow" ? { wait_ms: request.waitMs, after_live_revision: request.afterLiveRevision } : {}),
        ...("receiptIds" in request ? { receipt_ids: request.receiptIds } : {}) });
      return checkedInteractiveHistoryPage(response, request);
    } } : {}),
    ...(nativePresentation ? { presentation: createInteractivePresentationRuntime(invoke) } : {}),
    ...(nativeOriginalOutputs ? { originalOutputs: createInteractiveOriginalOutputRuntime(invoke) } : {}),
    ...(nativeCitations ? { citations: createInteractiveCitationRuntime(invoke) } : {}),
    ...(nativeSessionSidebar ? { async readSessionSidebar(workspaceId: string, pins: readonly WorkbenchSessionPin[], knownCatalogGeneration?: number) {
      if (pins.length > WORKBENCH_SESSION_PIN_LIMIT) return unconfirmed();
      const response = await framework("session", "sidebar", { pins, ...(knownCatalogGeneration === undefined ? {} : { known_catalog_generation: knownCatalogGeneration }) });
      return readSessionSidebar(response, workspaceId, pins, knownCatalogGeneration);
    } } : {}),
    ...(nativeSessionLinks ? {
      async copySessionLink(session: InteractiveSession) {
        const value = await framework("session", "link.copy", { ...interactiveScopeOf(session), owner_epoch: session.owner_epoch });
        if (!record(value) || typeof value.link !== "string") return unconfirmed();
        const target = parseWorkbenchConversationLink(value.link);
        if (target === null || !("shortId" in target) || target.conversation !== session.session.conversation_id) return unconfirmed();
        return { link: value.link, shortId: target.shortId };
      },
      async resolveSessionLink(link: string, workspaceId: string) {
        const target = parseWorkbenchConversationLink(link);
        if (target === null || ("workspace" in target && target.workspace !== workspaceId)) {
          throw new Error("conversation.framework.session_link_invalid");
        }
        const value = await framework("session", "link.resolve", { link });
        if (!record(value)) return unconfirmed();
        const session = readSession(value.session);
        if (session.state !== "open" || session.session.source_workspace_id !== workspaceId ||
            session.session.conversation_id !== target.conversation || ("project" in target && session.project_id !== target.project)) return unconfirmed();
        return session;
      },
    } : {}),
    policyDefaults: createWorkbenchPermissionRuntime(invoke).defaults,
    ...(readControlSnapshot === undefined ? {} : { draftModelOptions: async () => {
      const base = readDraftModelOptions(await readControlSnapshot());
      if (!nativeCliModelOptions) return base;
      try {
        const preview = readModelOptions(await invoke("llm_interactive_model_options", "llm.interactive.model_options", { draft: true }));
        const extra = preview.options.filter((row) => isOfficialCliModelRef(row.model_option_ref) &&
          row.capabilities.includes("official_cli_harness") && !base.options.some((option) => option.model_option_ref === row.model_option_ref));
        return { ...base, options: [...base.options, ...extra] };
      } catch {
        return base;
      }
    } }),
    async selectProjectDirectory({ request_id, project_id }) {
      const response = await framework("project", "directory.select", { request_id, ...(project_id === undefined ? {} : { project_id }) });
      if (!record(response) || response.request_id !== request_id) return unconfirmed();
      if (response.status === "cancelled" && response.directory_selection_ref === null && response.display_path === null) {
        return { request_id, status: "cancelled", directory_selection_ref: null, display_path: null };
      }
      if (response.status === "selected" && objectId(response.directory_selection_ref) && displayPath(response.display_path)) {
        return { request_id, status: "selected", directory_selection_ref: response.directory_selection_ref, display_path: response.display_path };
      }
      return unconfirmed();
    },
    async listProjects(cursor = null) {
      const response = await framework("project", "list", { cursor });
      if (!record(response) || !Array.isArray(response.projects) ||
        (response.next_cursor !== null && (typeof response.next_cursor !== "string" || response.next_cursor === cursor))) return unconfirmed();
      return { projects: response.projects.map((row) => readProject(row, nativeProjectPlugins)), nextCursor: response.next_cursor };
    },
    async listSessions(cursor = null, projectId = null) {
      const response = await framework("session", "list", { project_id: projectId, cursor });
      if (!record(response) || !Array.isArray(response.sessions) ||
        (response.next_cursor !== null && (typeof response.next_cursor !== "string" || response.next_cursor === cursor))) return unconfirmed();
      const sessions = response.sessions.map(readSession);
      if (projectId !== null && sessions.some((entry) => entry.project_id !== projectId)) return unconfirmed();
      return { sessions, nextCursor: response.next_cursor };
    },
    async mutateProject(operation) {
      const response = await framework("project", operation.action, operation.request);
      if (!record(response) || response.mutation_id !== operation.request.mutation_id) return unconfirmed();
      const project = readProject(response.project, nativeProjectPlugins);
      if ((operation.action !== "create" && project.project_id !== operation.request.project_id) ||
        (operation.action === "create" && project.parent_project_id !== (operation.request.parent_project_id ?? null)) ||
        ((operation.action === "create" || operation.action === "rename") && project.title !== operation.request.title.trim())) return unconfirmed();
      if (operation.action === "directory.update") {
        const { expected_revision, retain_grant_refs, directory_selection_refs } = operation.request;
        const folders = project.directories;
        if (!project.capabilities.set_directories || folders === undefined || project.revision <= expected_revision ||
          (project.revision === expected_revision + 1 &&
            (folders.length !== retain_grant_refs.length + directory_selection_refs.length ||
              retain_grant_refs.some((ref) => !folders.some((folder) => folder.grant_ref === ref))))) return unconfirmed();
      }
      return project;
    },
    async mutateSession(operation) {
      const response = await framework("session", operation.action, operation.request);
      if (!record(response) || response.mutation_id !== operation.request.mutation_id) return unconfirmed();
      const session = readSession(response.session);
      if (operation.action === "branch") {
        const { project_id, source } = operation.request;
        if (session.state !== "open" || session.permission_mode !== "user_approval" || session.logical_project !== (project_id === null) ||
          session.session.conversation_id === source.conversation_id ||
          (project_id === null ? session.project_id === source.project_id : session.project_id !== project_id || project_id !== source.project_id)) return unconfirmed();
        return session;
      }
      if ((operation.request.project_id !== null && session.project_id !== operation.request.project_id) ||
        (operation.action !== "create" && session.session.conversation_id !== operation.request.conversation_id) ||
        (operation.action === "delete" ? session.state !== "closed" : session.state !== "open") ||
        ("title" in operation.request && session.title !== operation.request.title.trim()) ||
        ("permission_mode" in operation.request && session.permission_mode !== operation.request.permission_mode) ||
        (operation.action === "create" && session.logical_project !== (operation.request.project_id === null))) return unconfirmed();
      return session;
    },
    async readDirectoryReceipt(operation) {
      const subject = "project" in operation ? operation.project : operation.session;
      const kind = "project" in operation ? "project" : "session";
      const request = subject.request;
      const value = await invoke("conversation_framework_mutation_receipt", "conversation.framework.mutation.receipt",
        { operation: kind + "." + subject.action, request });
      if (!record(value)) return unconfirmed();
      if (value.status === "unknown") return { status: "unknown" };
      if (value.status !== "committed" || !objectId(value.project_id) ||
        (kind === "project" ? value.conversation_id !== null : !objectId(value.conversation_id)) ||
        ("project_id" in request && request.project_id !== null && request.project_id !== value.project_id) ||
        ("conversation_id" in request && request.conversation_id !== value.conversation_id) ||
        ("source" in request && (request.source.conversation_id === value.conversation_id ||
          (request.project_id === null ? request.source.project_id === value.project_id : request.source.project_id !== value.project_id)))) return unconfirmed();
      return { status: "committed", project_id: value.project_id, conversation_id: value.conversation_id as string | null };
    },
    async resolveApproval(operation) {
      const result = readApprovalSettlement(await framework("approval", "resolve", operation));
      const status = operation.decision === "deny" ? "denied" : "approved";
      if (result.approval_id !== operation.approval_id || result.action_sha256 !== operation.action_sha256 ||
        result.permission_revision !== operation.permission_revision || result.status !== status) return unconfirmed();
      return { ...result, status };
    },
    async readAgents(scope, cursor = null) {
      const value = await framework("agent", "view", { ...scope, cursor });
      if (!record(value) || (value.manager_uid !== null && !objectId(value.manager_uid)) || !integer(value.remaining) ||
        (value.next_cursor !== null && (!objectId(value.next_cursor) || value.next_cursor === cursor)) ||
        !Array.isArray(value.children) || !Array.isArray(value.active_peers)) return unconfirmed();
      return { self: readAgent(value.self), managerUid: value.manager_uid, children: value.children.map(readAgent),
        peers: value.active_peers.map(readAgent), remaining: value.remaining, nextCursor: value.next_cursor };
    },
    async modelOptions(scope) {
      return readModelOptions(await invoke("llm_interactive_model_options", "llm.interactive.model_options", scope));
    },
    async turn(operation) {
      if (operation.action === "context.compact") {
        return checkedInteractiveReceipt(operation, await invoke("llm_interactive_context_compact", "llm.interactive.context.compact", operation.request));
      }
      return checkedInteractiveReceipt(operation, await invoke(`llm_interactive_turn_${operation.action}`,
        `llm.interactive.turn.${operation.action}`, operation.request));
    },
    async readCompactionReceipt(scope, requestId) {
      const response = await invoke("llm_interactive_context_receipt", "llm.interactive.context.receipt", { ...scope, request_id: requestId });
      if (!record(response)) return unconfirmed();
      if (response.receipt === null) return null;
      const receipt = readReceipt(response.receipt);
      if (receipt.request_id !== requestId || receipt.action !== "context.compact") return unconfirmed();
      return receipt;
    },
    async readEvents(scope, afterSequence, limit = 50, waitMs = 0, afterLiveRevision) {
      const response = await invoke("llm_interactive_events_read", "llm.interactive.events.read", { ...scope, after_sequence: afterSequence, limit,
        ...(waitMs === 0 ? {} : { wait_ms: waitMs }),
        ...(afterLiveRevision === undefined ? {} : { after_live_revision: afterLiveRevision }) });
      return checkedInteractiveEventPage(response, afterSequence, limit);
    },
  };
}

export const interactiveConversationRuntime = createInteractiveConversationRuntime(invokeDesktopCommand, {
  nativeMcp: true, nativeOriginalOutputs: true, nativeCitations: true, nativeProjectPlugins: true, nativePresentation: true, nativeSessionSidebar: true,
  nativeHistory: true, nativeSessionLinks: true, nativeCliModelOptions: true,
  readControlSnapshot: llmWorkbenchRuntime.snapshot,
});
