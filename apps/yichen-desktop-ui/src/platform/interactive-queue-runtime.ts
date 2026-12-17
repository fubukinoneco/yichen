import type { InteractiveConversationRef, InteractiveTurnRef } from "./interactive-conversation-runtime.js";
import { interactiveAttachmentIds } from "./interactive-attachment-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type QueueEntry = Readonly<{ entry_id: string; turn_id: string; turn_epoch: string; text: string;
  model_option_ref: string | null; attachment_ids: readonly string[] }>;
export type InteractiveQueue = Readonly<{ revision: number; paused: boolean; entries: readonly QueueEntry[] }>;
type MutationBase = InteractiveConversationRef & Readonly<{ request_id: string; expected_revision: number }>;
type QueueStartRequest = MutationBase & (
  | Readonly<{ entry_id?: string; expected_turn_id?: never; expected_turn_epoch?: never }>
  | Readonly<{ entry_id: string; expected_turn_id: string; expected_turn_epoch: string }>
);
export type QueueMutation =
  | Readonly<{ action: "update"; request: MutationBase & Readonly<{ entry_id: string; text: string }> }>
  | Readonly<{ action: "remove"; request: MutationBase & Readonly<{ entry_id: string }> }>
  | Readonly<{ action: "reorder"; request: MutationBase & Readonly<{ entry_ids: readonly string[] }> }>
  | Readonly<{ action: "start"; request: QueueStartRequest }>;
type QueuePromotionStatus = "pending" | "included" | "not_included";
export type QueuePromotion = InteractiveTurnRef & Readonly<{ request_id: string; entry_id: string; text: string; status: "pending" }>;
export type QueueMutationReceipt = Readonly<{ request_id: string; request_sha256: string; revision: number }> & (
  | Readonly<{ action: "queue.update" | "queue.remove" | "queue.reorder"; disposition: "applied" }>
  | (InteractiveTurnRef & Readonly<{ action: "queue.start"; disposition: "accepted" }>)
  | (InteractiveTurnRef & Readonly<{ action: "queue.start"; disposition: "queued"; entry_id: string;
    promotion?: Readonly<{ status: QueuePromotionStatus; text: string }> }>)
);
export type InteractiveQueueRuntime = Readonly<{
  read: (scope: InteractiveConversationRef) => Promise<InteractiveQueue>;
  readReceipt: (scope: InteractiveConversationRef, requestId: string) => Promise<Readonly<Record<string, unknown>> | null>;
  mutate: (operation: QueueMutation) => Promise<QueueMutationReceipt>;
}>;
type Invoke = <Request>(name: string, operation: string, request: Request) => Promise<unknown>;
function object(value: unknown): value is Record<string, unknown> { return value !== null && typeof value === "object" && !Array.isArray(value); }
const id = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
const digest = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{64}$/u.test(value);
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.queue_unconfirmed", ""); }

function targetsActiveTurn(request: QueueStartRequest): boolean {
  return request.expected_turn_id !== undefined || request.expected_turn_epoch !== undefined;
}

export function isQueuePromotion(operation: QueueMutation): boolean {
  return operation.action === "start" && targetsActiveTurn(operation.request);
}

export function checkedQueuePromotion(value: unknown): QueuePromotion {
  if (!object(value) || !id(value.request_id) || !id(value.entry_id) || !id(value.turn_id) || !id(value.turn_epoch) ||
      value.status !== "pending" || typeof value.text !== "string" || value.text.length === 0) return invalid();
  return { request_id: value.request_id, entry_id: value.entry_id, turn_id: value.turn_id, turn_epoch: value.turn_epoch, text: value.text, status: "pending" };
}

export function checkedInteractiveQueue(value: unknown): InteractiveQueue {
  if (!object(value) || typeof value.revision !== "number" || !Number.isSafeInteger(value.revision) || value.revision < 0 ||
      typeof value.paused !== "boolean" || !Array.isArray(value.entries) || value.entries.length > 100) return invalid();
  const entries = value.entries.map((entry) => {
    if (!object(entry) || !id(entry.entry_id) || !id(entry.turn_id) || !id(entry.turn_epoch) || typeof entry.text !== "string" ||
      !(entry.model_option_ref === null || typeof entry.model_option_ref === "string") || !interactiveAttachmentIds(entry.attachment_ids)) return invalid();
    return { entry_id: entry.entry_id, turn_id: entry.turn_id, turn_epoch: entry.turn_epoch, text: entry.text,
      model_option_ref: entry.model_option_ref, attachment_ids: [...entry.attachment_ids] };
  });
  if (new Set(entries.map((entry) => entry.entry_id)).size !== entries.length) return invalid();
  return { revision: value.revision, paused: value.paused, entries };
}
export function checkedQueueMutationReceipt({ action, request }: QueueMutation, result: unknown): QueueMutationReceipt {
  if (!object(result) || result.request_id !== request.request_id || !digest(result.request_sha256) ||
      typeof result.revision !== "number" || result.revision !== request.expected_revision + 1 || !Number.isSafeInteger(result.revision)) return invalid();
  const base = { request_id: request.request_id, request_sha256: result.request_sha256, revision: result.revision };
  if (action === "start") {
    if (result.action !== "queue.start" || !id(result.turn_id) || !id(result.turn_epoch)) return invalid();
    const started = { ...base, action: "queue.start" as const, turn_id: result.turn_id, turn_epoch: result.turn_epoch };
    if (!targetsActiveTurn(request)) {
      if (result.disposition !== "accepted" || result.promotion !== undefined) return invalid();
      return { ...started, disposition: "accepted" };
    }
    if (!id(request.entry_id) || result.entry_id !== request.entry_id || result.turn_id !== request.expected_turn_id ||
        result.turn_epoch !== request.expected_turn_epoch || result.disposition !== "queued") return invalid();
    const queued = { ...started, disposition: "queued" as const, entry_id: request.entry_id };
    if (result.promotion === undefined) return queued;
    const info = result.promotion;
    if (!object(info) || (info.status !== "pending" && info.status !== "included" && info.status !== "not_included") ||
        typeof info.text !== "string" || info.text.length === 0) return invalid();
  return { ...queued, promotion: { status: info.status, text: info.text } };
  }
  const expected = ("queue." + action) as "queue.update" | "queue.remove" | "queue.reorder";
  if (result.action !== expected || result.disposition !== "applied") return invalid();
  return { ...base, action: expected, disposition: "applied" };
}

export function createInteractiveQueueRuntime(invoke: Invoke): InteractiveQueueRuntime {
  return {
    read: async (scope) => checkedInteractiveQueue(await invoke("llm_interactive_queue_list", "llm.interactive.queue.list", scope)),
    readReceipt: async (scope, requestId) => {
      const result = await invoke("llm_interactive_queue_receipt", "llm.interactive.queue.receipt", { ...scope, request_id: requestId });
      if (!object(result)) return invalid();
      const receipt = result.receipt;
      if (receipt === null) return null;
      if (!object(receipt) || receipt.request_id !== requestId || !digest(receipt.request_sha256)) return invalid();
      return receipt;
    },
    mutate: async (operation) => {
      const { action, request } = operation;
      if (action === "start" && targetsActiveTurn(request) &&
          (!id(request.entry_id) || !id(request.expected_turn_id) || !id(request.expected_turn_epoch))) {
        throw new DesktopRuntimeError("llm.interactive.input_invalid", "");
      }
      const result = await invoke(`llm_interactive_queue_${action}`, `llm.interactive.queue.${action}`, request);
      return checkedQueueMutationReceipt(operation, result);
    },
  };
}
export const interactiveQueueRuntime = createInteractiveQueueRuntime(invokeDesktopCommand);
