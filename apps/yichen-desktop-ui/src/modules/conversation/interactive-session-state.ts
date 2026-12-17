import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import type { InteractiveApprovalClosure, InteractiveTurnCommand, InteractiveTurnRef } from "../../platform/interactive-conversation-runtime.js";
import type { QueueMutation } from "../../platform/interactive-queue-runtime.js";
import type { InteractiveAttachment, InteractiveAttachmentRuntime } from "../../platform/interactive-attachment-runtime.js";
import type { ConversationModelChoice } from "./conversation-model-picker.js";
import type { InteractiveBackupExport } from "../../platform/interactive-inspector-runtime.js";
import { PrivateComposer, PrivateComposerAccessLost, PrivateComposerConflict, PrivateComposerRecordTooLarge,
  type PrivateComposerPort } from "./private-composer.js";

export type InteractivePendingTurn = Readonly<{
  command: InteractiveTurnCommand;
  state: "preparing" | "submitting" | "accepted" | "unknown";
  draftRevision: number;
}>;
type InteractiveFirstSend = Readonly<{
  modelRef: string; draftRevision: number; choice: ConversationModelChoice; isCurrent: () => boolean;
}>;
export type InteractivePendingQueue = Readonly<{ operation: QueueMutation; state: "submitting" | "unknown" }>;
type Followup = Readonly<{ mode: "queue" }> | Readonly<{ mode: "steer"; turn: InteractiveTurnRef }>;
export type InteractiveApprovalDecisionState = "submitting" | "approved" | "approved_with_feedback" | "denied" | "unknown" | InteractiveApprovalClosure;
export type InteractiveBackupExportState = Readonly<{ status: "submitting" | "unknown" | "unavailable" }> | InteractiveBackupExport;

export type AttachmentCommand =
  | Readonly<{ action: "add"; request: Parameters<InteractiveAttachmentRuntime["add"]>[0] }>
  | Readonly<{ action: "remove"; request: Parameters<InteractiveAttachmentRuntime["remove"]>[0] }>;
export type InteractiveAttachmentDraft = Readonly<{
  items: readonly InteractiveAttachment[];
  known: ReadonlyMap<string, InteractiveAttachment>;
  previewId: string | null;
  phase: "idle" | "selecting" | "mutating";
  operationId: string | null;
  pending: AttachmentCommand | null;
  error: string | null;
  revision: number;
}>;
export const emptyInteractiveAttachments = (): InteractiveAttachmentDraft => ({
  items: [], known: new Map(), previewId: null, phase: "idle", operationId: null, pending: null, error: null, revision: 0,
});

type Draft = Readonly<{
  privateStatus: "ready" | "opening" | "checking" | "unavailable" | "conflict" | "denied";
  privateDraftTooLarge: boolean;
  text: string; revision: number; choice: ConversationModelChoice; followup: Followup;
  firstSend: InteractiveFirstSend | null;
  pending: InteractivePendingTurn | null; stop: InteractivePendingTurn | null;
  compaction: InteractivePendingTurn | null;
  queueMutation: InteractivePendingQueue | null;
  queueReceiptRevision: number;
  approvals: ReadonlyMap<string, InteractiveApprovalDecisionState>;
  error: string | null;
  attachments: InteractiveAttachmentDraft;
  backupExports: ReadonlyMap<string, InteractiveBackupExportState>;
}>;

export function privateComposerDenied(code: string): boolean {
  return code === "beichen.personal_mode_required" ||
    /[_.](?:denied|identity_changed|context_changed|scope_changed|authentication_required|local_owner_required|local_owner_surface_required)$/u.test(code);
}

export function createInteractiveSessionState(port?: PrivateComposerPort) {
  const privateDraft = port ? new PrivateComposer(port) : null;
  let opening: Promise<void> | null = null;
  let loadingSaved = false;
  let generation = 0;
  let state: Draft = { privateStatus: privateDraft ? "opening" : "ready", privateDraftTooLarge: false,
    text: "", revision: 0, choice: { kind: "default" }, followup: { mode: "queue" }, firstSend: null,
    pending: null, stop: null, compaction: null, queueMutation: null,
    queueReceiptRevision: 0, approvals: new Map(), error: null, attachments: emptyInteractiveAttachments(), backupExports: new Map() };
  const listeners = new Set<() => void>();
  const publish = (value: Draft) => { state = value; for (const listener of listeners) listener(); };
  function flush() {
    return privateDraft?.save(state.text, state.revision, state.pending) ?? Promise.resolve();
  }
  function autosave() {
    const { revision, pending } = state;
    const ticket = generation;
    return flush().catch((error: unknown) => {
      if (ticket !== generation) return;
      if (error instanceof PrivateComposerRecordTooLarge) {
        if (state.revision === revision && state.pending === pending && !state.privateDraftTooLarge)
          publish({ ...state, privateDraftTooLarge: true });
      } else failed(error);
    });
  }
  function failed(cause: unknown) {
    const code = interactiveErrorCode(cause);
    const denied = cause instanceof PrivateComposerAccessLost || privateComposerDenied(code);
    loadingSaved = false;
    if (denied) {
      generation++; opening = null; privateDraft?.revoke();
      publish({ ...state, privateStatus: "denied", privateDraftTooLarge: false, text: "", revision: 0, pending: null, firstSend: null });
    } else {
      const conflict = cause instanceof PrivateComposerConflict || code === "desktop.private_composer_conflict";
      publish({ ...state, privateStatus: conflict ? "conflict" : "unavailable", privateDraftTooLarge: false, firstSend: null });
    }
  }
  function checkPrivate(loadSaved = false) {
    if (!privateDraft || opening) return;
    const ticket = generation;
    const bound = privateDraft.authorized;
    loadingSaved = loadSaved;
    const read = bound ? privateDraft.recheck(loadSaved) : privateDraft.open();
    opening = read.then(async (record) => {
      if (ticket !== generation) return;
      // A first-send transfer from the new-conversation composer is newer.
      if (!bound && state.revision === 0) {
        publish({ ...state, ...record, privateStatus: "ready" });
        return;
      }
      if (loadSaved) publish({ ...state, text: record?.text ?? "", revision: record?.revision ?? 0, pending: record?.pending ?? null });
      // The editor stays usable while a recheck is in flight. Confirm the
      // newest edit, not the version that happened to be on screen at click.
      while (ticket === generation) {
        const { revision, pending } = state;
        let tooLarge = false;
        try { await flush(); }
        catch (error) {
          if (!(error instanceof PrivateComposerRecordTooLarge)) throw error;
          tooLarge = true;
        }
        if (ticket !== generation) return;
        if (revision === state.revision && pending === state.pending) {
          loadingSaved = false;
          publish({ ...state, privateStatus: "ready", privateDraftTooLarge: tooLarge });
          return;
        }
      }
    }).catch((error: unknown) => { if (ticket === generation) failed(error); })
      .finally(() => { if (ticket === generation) opening = null; });
    if (state.privateStatus !== "opening") publish({ ...state, privateStatus: "checking" });
    return opening;
  }
  return {
    hasPrivate: privateDraft !== null,
    canEditDraft: () => privateDraft === null || privateDraft.authorized && !loadingSaved,
    flush,
    openPrivate() {
      if (state.privateStatus === "opening") return checkPrivate();
    },
    recoverPrivate(loadSaved = false) {
      if (loadSaved
        ? state.privateStatus !== "conflict" || state.pending !== null
        : !["unavailable", "conflict", "denied"].includes(state.privateStatus)) return;
      return checkPrivate(loadSaved);
    },
    revokePrivate() {
      if (!privateDraft) return;
      generation++; opening = null; loadingSaved = false; privateDraft.revoke();
      publish({ ...state, privateStatus: "opening", privateDraftTooLarge: false, text: "", revision: 0, pending: null, firstSend: null });
    },
    read: () => state,
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    update(next: (current: Draft) => Draft) {
      const value = next(state);
      if (value === state) return;
      const changed = value.text !== state.text || value.pending !== state.pending || value.revision !== state.revision;
      publish(changed && value.privateDraftTooLarge ? { ...value, privateDraftTooLarge: false } : value);
      if (changed && privateDraft && value.privateStatus === "ready") void autosave();
    },
  };
}
export type InteractiveSessionState = ReturnType<typeof createInteractiveSessionState>;

const preflightRefusals = new Map<string, string>([
  // This code describes previous work, not uncertainty about the current request.
  ["llm.interactive.outcome_unknown", "上一轮的操作结果尚未确认"],
  ["conversation.framework.effect_result_unknown", "上一轮外部操作结果尚未确认"],
  ["conversation.framework.agent_safe_boundary_required", "当前会话未满足安全边界要求"],
  ["conversation.framework.directory_capacity", "会话或项目数量已达上限"],
  ["conversation.framework.directory_selection_changed", "目录选择已变化，请重新选择"],
  ["conversation.framework.history_unavailable", "会话历史暂不可用"],
  ["conversation.framework.native_authority_unavailable", "本地权限状态暂不可用"],
  ["conversation.framework.native_identity_changed", "当前身份已切换"],
  ["conversation.framework.project_depth_exceeded", "项目嵌套层级已达上限"],
  ["conversation.framework.project_directory_write_failed", "项目目录写入失败"],
  ["llm.interactive.authority_unavailable", "当前权限状态暂不可用"],
  ["llm.interactive.continuation_pending", "当前会话有一轮待继续"],
  ["llm.interactive.queue_entry_interrupted", "该队列项的运行准备已中断"],
  ["llm.interactive.queue_entry_missing", "该队列项已不存在"],
  ["llm.interactive.queue_conflict", "队列状态已变化"],
  ["llm.interactive.turn_compacting", "当前轮次正在压缩上下文"],
  ["llm.interactive.cli_steer_unsupported", "官方 CLI 轮次不接收插话"],
  ["llm.interactive.turn_busy", "当前会话已有一轮正在运行"],
  ["llm.interactive.turn_stale", "目标轮次已变化"],
  ["llm.interactive.model_denied", "当前模型未获授权"],
  ["llm.interactive.model_unavailable", "当前模型不可用"],
  ["llm.interactive.runtime_unavailable", "工作台暂不可用"],
  ["llm.workbench.runtime_unavailable", "工作台暂不可用"],
  ["llm.workbench.not_ready", "工作台尚未就绪"],
  ["llm.workbench.not_running", "工作台尚未运行"],
  ["validation.host_feature_unavailable", "当前环境不支持此操作"],
  ["validation.request_rejected", "请求不符合要求"],
  ["validation.session_unavailable", "当前会话不可用"],
  ["conversation.framework.plugin_catalog_unavailable", "插件资料不可用"],
  ["conversation.framework.plugin_object_unavailable", "插件资料不可用"],
  ["conversation.framework.local_owner_required", "此操作仅可在本机工作区执行"],
  ["identity.authentication_required", "当前登录已失效"],
]);

const refusalSuffixes = [
  [/[_.]invalid$/u, "请求不符合要求"],
  [/[_.]denied$/u, "没有执行此操作的权限"],
  [/[_.]not_found$/u, "操作目标已不存在"],
  [/[_.]closed$/u, "会话已关闭"],
  [/[_.]stale$/u, "操作目标已变化"],
  [/[_.]expired$/u, "操作已过期"],
  [/[_.]unsupported$/u, "当前环境不支持此操作"],
  [/[_.]busy$/u, "操作目标正忙"],
  [/[_.]conflict$/u, "操作与最新状态冲突"],
  [/[_.]paused$/u, "操作目标已暂停"],
  [/[_.]queue_full$/u, "队列已满"],
  [/[_.]source_unavailable$/u, "所需数据源不可用"],
  [/[_.]model_unavailable$/u, "当前模型不可用"],
] as const;

export function interactiveMutationRefusalReason(cause: unknown): string | null {
  const code = interactiveErrorCode(cause);
  // A malformed reply or severed connection can follow a committed mutation.
  if (/[_.](?:(?:response(?:_envelope)?|receipt|protocol)_invalid|(?:connection|transport|protocol)_closed)$/u.test(code)) return null;
  return preflightRefusals.get(code) ?? refusalSuffixes.find(([suffix]) => suffix.test(code))?.[1] ?? null;
}

export function interactiveMutationUnconfirmed(cause: unknown): boolean {
  return interactiveMutationRefusalReason(cause) === null;
}

export function interactiveApprovalClosure(cause: unknown): InteractiveApprovalClosure | null {
  switch (interactiveErrorCode(cause)) {
    case "conversation.framework.approval_expired": return "expired";
    case "conversation.framework.approval_invalidated": return "invalidated";
    case "conversation.framework.approval_stopped": return "stopped";
    default: return null;
  }
}

export function interactiveErrorCode(cause: unknown): string {
  return cause instanceof DesktopRuntimeError && /^[a-z0-9_.-]{1,160}$/u.test(cause.code) ? cause.code : "llm.interactive.response_unconfirmed";
}
