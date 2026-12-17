import { interactiveAttachmentIds } from "./interactive-attachment-runtime.js";
import { DesktopRuntimeError } from "./ipc-client.js";

const itemTypes = ["user_message", "assistant_message", "reasoning", "tool_call", "tool_result"] as const;
export type InteractiveItem = Readonly<{
  turn_id: string; turn_epoch: string; item_id: string; item_type: (typeof itemTypes)[number];
  channel?: "commentary" | "partial_answer" | "final_answer"; text?: string; attachment_ids?: readonly string[];
  descriptor_ref?: string; call_id?: string; status?: "completed" | "failed" | "denied" | "approval_feedback_pending" | "unknown";
  part_index?: number; complete?: boolean;
}>;
export type DesignWritingPreview = Readonly<{
  format: "chat" | "docx" | "pptx" | null; title: string; page_number: number; page_title: string; body: string;
}>;
export type InteractiveLiveSnapshot = Readonly<{
  revision: number; items: readonly InteractiveItem[]; designPreview?: DesignWritingPreview;
}>;
const id = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.item_invalid", ""); }

export function checkedInteractiveItem(value: unknown, phase?: "started" | "completed"): InteractiveItem {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return invalid();
  const item = value as Record<string, unknown>;
  const itemType = itemTypes.find((type) => type === item.item_type);
  const message = itemType === "assistant_message" || itemType === "user_message";
  const tool = itemType === "tool_call" || itemType === "tool_result";
  const { channel, text, descriptor_ref, call_id, status, part_index, complete, attachment_ids } = item;
  if (!id(item.turn_id) || !id(item.turn_epoch) || !id(item.item_id) || itemType === undefined ||
      (channel !== undefined && (itemType !== "assistant_message" || (channel !== "commentary" && channel !== "partial_answer" && channel !== "final_answer"))) ||
      (text !== undefined && (typeof text !== "string" || phase === "started" || tool)) ||
      (attachment_ids !== undefined && (itemType !== "user_message" || !interactiveAttachmentIds(attachment_ids) ||
        phase === "started" || (part_index !== undefined && part_index !== 0))) ||
      (part_index !== undefined && (typeof part_index !== "number" || !Number.isSafeInteger(part_index) || part_index < 0 ||
        typeof complete !== "boolean" || text === undefined || phase === "started")) ||
      (part_index === undefined && complete !== undefined) ||
      (tool && (typeof descriptor_ref !== "string" || !descriptor_ref || descriptor_ref.length > 256 || !id(call_id))) ||
      (!tool && (descriptor_ref !== undefined || call_id !== undefined)) ||
      (status !== undefined && (itemType !== "tool_result" || phase === "started" ||
        (status !== "completed" && status !== "failed" && status !== "denied" && status !== "approval_feedback_pending" && status !== "unknown"))) ||
      (itemType === "tool_result" && status === undefined)) return invalid();
  return {
    turn_id: item.turn_id, turn_epoch: item.turn_epoch, item_id: item.item_id, item_type: itemType,
    ...(channel === undefined ? {} : { channel }), ...(text === undefined || !message ? {} : { text }),
    ...(attachment_ids === undefined ? {} : { attachment_ids: [...attachment_ids] }),
    ...(descriptor_ref === undefined ? {} : { descriptor_ref: descriptor_ref as string }),
    ...(call_id === undefined ? {} : { call_id: call_id as string }),
    ...(status === undefined ? {} : { status }),
    ...(part_index === undefined ? {} : { part_index, complete: complete as boolean }),
  };
}

// A bad optional preview must never invalidate the actual history or enter an assistant item.
function writingPreview(value: unknown): DesignWritingPreview | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== 5) return;
  const { format, title, page_number, page_title, body } = value as Record<string, unknown>;
  if ((format !== null && format !== "chat" && format !== "docx" && format !== "pptx") ||
      typeof title !== "string" || typeof page_title !== "string" || typeof body !== "string" ||
      typeof page_number !== "number" || !Number.isInteger(page_number) || page_number < 1 || page_number > 200 ||
      [...title].length > 128 || [...page_title].length > 128 ||
      body.length > 12 * 1024 || new TextEncoder().encode(body).length > 12 * 1024 ||
      (!title && !page_title && !body)) return;
  return { format, title, page_number, page_title, body };
}

export function checkedInteractiveLiveSnapshot(revision: unknown, values: unknown, preview?: unknown): InteractiveLiveSnapshot {
  if (typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 0 ||
      !Array.isArray(values) || values.length > 32 || (revision === 0 && values.length !== 0)) return invalid();
  const items = values.map((value) => checkedInteractiveItem(value));
  const first = items[0];
  if (items.some((item) => item.item_type !== "assistant_message" || item.text === undefined || item.part_index !== undefined ||
      item.turn_id !== first?.turn_id || item.turn_epoch !== first?.turn_epoch) ||
      new Set(items.map((item) => item.item_id)).size !== items.length) return invalid();
  const designPreview = revision > 0 ? writingPreview(preview) : undefined;
  return designPreview ? { revision, items, designPreview } : { revision, items };
}
