import type { InteractiveTurnRef } from "./interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "./ipc-client.js";

export type InteractiveContextCapacity = Readonly<{
  conversation_window_tokens: number;
  channel_window_tokens: number | null;
  channel_window_source: string;
  input_limit_tokens: number;
}>;

export type InteractiveContext = InteractiveTurnRef & Readonly<{
  window_tokens: number | null;
  input_limit_tokens: number;
  output_reserve_tokens: number;
  soft_limit_tokens: number;
  input_tokens: number | null;
  media_tokens: number | null;
  source: string;
  window_source: string;
  capacity?: InteractiveContextCapacity;
}>;
export type InteractiveCompaction = InteractiveTurnRef & Readonly<{ before_tokens: number }> & (
  | Readonly<{ state: "started" }>
  | Readonly<{ state: "completed"; after_tokens: number; checkpoint_id: string }>
  | Readonly<{ state: "failed"; code: string }>
);

const count = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const nullable = (value: unknown): value is number | null => value === null || count(value);
const id = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
const source = (value: unknown): value is string => typeof value === "string" && value.length > 0 && value.length <= 120;
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.context_unconfirmed", ""); }

export function checkedInteractiveContextCapacity(value: Record<string, unknown>): InteractiveContextCapacity | undefined {
  const { conversation_window_tokens, channel_window_tokens, channel_window_source, input_limit_tokens } = value;
  if (conversation_window_tokens === undefined && channel_window_tokens === undefined && channel_window_source === undefined) return undefined;
  if (!count(conversation_window_tokens) || conversation_window_tokens === 0 || !nullable(channel_window_tokens) ||
      channel_window_tokens === 0 || !source(channel_window_source) ||
      (channel_window_tokens === null) !== (channel_window_source === "unknown") ||
      !count(input_limit_tokens) || input_limit_tokens === 0 ||
      input_limit_tokens >= Math.min(conversation_window_tokens, channel_window_tokens ?? Infinity)) return invalid();
  return { conversation_window_tokens, channel_window_tokens, channel_window_source, input_limit_tokens };
}

export function checkedInteractiveContext(value: Record<string, unknown>): InteractiveContext {
  const { turn_id, turn_epoch, window_tokens, input_limit_tokens, output_reserve_tokens, soft_limit_tokens, input_tokens, media_tokens } = value;
  if (!id(turn_id) || !id(turn_epoch) || !nullable(window_tokens) || !count(input_limit_tokens) || input_limit_tokens === 0 ||
      !count(output_reserve_tokens) || output_reserve_tokens === 0 || !count(soft_limit_tokens) || soft_limit_tokens === 0 ||
      soft_limit_tokens > input_limit_tokens || (window_tokens !== null && input_limit_tokens + output_reserve_tokens > window_tokens) ||
      !nullable(input_tokens) || !nullable(media_tokens) || !source(value.source) || !source(value.window_source) ||
      (input_tokens !== null && ((window_tokens === null &&
        (value.source !== "compatibility_estimate" || value.window_source !== "unknown")) ||
        (media_tokens !== null && media_tokens > input_tokens)))) return invalid();
  const capacity = checkedInteractiveContextCapacity(value);
  if (capacity !== undefined && input_limit_tokens + output_reserve_tokens >
      Math.min(capacity.conversation_window_tokens, capacity.channel_window_tokens ?? Infinity)) return invalid();
  return { turn_id, turn_epoch, window_tokens, input_limit_tokens, output_reserve_tokens, soft_limit_tokens,
    input_tokens, media_tokens, source: value.source, window_source: value.window_source, ...(capacity ? { capacity } : {}) };
}

export function checkedInteractiveCompaction(value: Record<string, unknown>): InteractiveCompaction {
  if (!id(value.turn_id) || !id(value.turn_epoch) || !count(value.before_tokens)) return invalid();
  const base = { turn_id: value.turn_id, turn_epoch: value.turn_epoch, before_tokens: value.before_tokens };
  if (value.state === "started") return { ...base, state: value.state };
  if (value.state === "completed" && count(value.after_tokens) && id(value.checkpoint_id)) {
    return { ...base, state: value.state, after_tokens: value.after_tokens, checkpoint_id: value.checkpoint_id };
  }
  if (value.state === "failed" && typeof value.code === "string" && /^[a-z0-9_.-]{1,160}$/u.test(value.code)) {
    return { ...base, state: value.state, code: value.code };
  }
  return invalid();
}
