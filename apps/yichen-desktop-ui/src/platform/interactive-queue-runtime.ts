import type { InteractiveConversationRef, InteractiveTurnRef } from "./interactive-conversation-runtime.js";
import { interactiveAttachmentIds } from "./interactive-attachment-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type QueueEntry = Readonly<{ entry_id: string; turn_id: string; turn_epoch: string; text: string;
  model_option_ref: string | null; attachment_ids: readonly string[] }>;
export type InteractiveQueue = Readonly<{ revision: number; paused: boolean; entries: readonly QueueEntry[] }>;
type MutationBase = InteractiveConversationRef & Readonly<{ request_id: string; expected_revision: number }>;
export type QueueMutation =
  | Readonly<{ action: "update"; request: MutationBase & Readonly<{ entry_id: string; text: string }> }>
  | Readonly<{ action: "remove"; request: MutationBase & Readonly<{ entry_id: string }> }>
  | Readonly<{ action: "reorder"; request: MutationBase & Readonly<{ entry_ids: readonly string[] }> }>
  | Readonly<{ action: "start"; request: MutationBase & Readonly<{ entry_id?: string }> }>;
export type QueueMutationReceipt = Readonly<{ request_id: string; request_sha256: string; revision: number }> & (
  | Readonly<{ action: "queue.update" | "queue.remove" | "queue.reorder"; disposition: "applied" }>
  | (InteractiveTurnRef & Readonly<{ action: "queue.start"; disposition: "accepted" }>)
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
    if (result.action !== "queue.start" || result.disposition !== "accepted" || !id(result.turn_id) || !id(result.turn_epoch)) return invalid();
    return { ...base, action: "queue.start", disposition: "accepted", turn_id: result.turn_id, turn_epoch: result.turn_epoch };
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
      const result = await invoke(`llm_interactive_queue_${action}`, `llm.interactive.queue.${action}`, request);
      return checkedQueueMutationReceipt(operation, result);
    },
  };
}
export const interactiveQueueRuntime = createInteractiveQueueRuntime(invokeDesktopCommand);
