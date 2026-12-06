import { DesktopRuntimeError } from "./ipc-client.js";

const kinds = ["queue", "approval", "model", "tool", "compaction"] as const;
const states = ["open", "completed", "interrupted", "unknown"] as const;
const outcomes = ["succeeded", "failed", "unknown", "cancelled", "approved", "denied", "expired", "invalidated", "escalated", "activated", "removed", "not_executed"] as const;
const links = ["model_step_id", "tool_effect_id", "tool_attempt_id", "approval_id", "queue_entry_id", "lane_agent_uid", "parent_turn_id"] as const;
const referencesByKind = {
  queue: ["queue_entry_id"], approval: ["approval_id"], model: ["model_step_id"],
  compaction: ["model_step_id"], tool: ["tool_effect_id", "tool_attempt_id"],
} as const;
const outcomesByKind: Record<(typeof kinds)[number], readonly (typeof outcomes)[number][]> = {
  queue: ["activated", "removed"], approval: ["approved", "denied", "expired", "invalidated", "escalated"],
  model: ["succeeded", "failed", "cancelled", "not_executed"], compaction: ["succeeded", "failed", "cancelled", "not_executed"],
  tool: ["succeeded", "failed", "cancelled", "not_executed"],
};

export type InteractiveTimingSegment = Readonly<{
  turn_id: string; turn_epoch: string; segment_id: string; clock_epoch: string;
  kind: (typeof kinds)[number]; state: (typeof states)[number]; outcome?: (typeof outcomes)[number];
  start_unix_ms: number | null; start_offset_ms: number | null; end_offset_ms: number | null; duration_ms: number | null;
}> & Readonly<Partial<Record<(typeof links)[number], string>>>;

const isId = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
const isTime = (value: unknown): value is number | null => value === null ||
  (typeof value === "number" && Number.isSafeInteger(value) && value >= 0);
const oneOf = <T extends string>(value: unknown, options: readonly T[]): value is T => options.some((option) => option === value);
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.timing_invalid", ""); }

export function checkedInteractiveTiming(value: unknown): InteractiveTimingSegment {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return invalid();
  const item = value as Record<string, unknown>;
  const { turn_id, turn_epoch, segment_id, clock_epoch, kind, state, outcome, start_unix_ms, start_offset_ms, end_offset_ms, duration_ms } = item;
  if (!isId(turn_id) || !isId(turn_epoch) || !isId(segment_id) || !isId(clock_epoch) || !oneOf(kind, kinds) || !oneOf(state, states) ||
    (outcome !== undefined && !oneOf(outcome, outcomes)) || !isTime(start_unix_ms) || !isTime(start_offset_ms) ||
    !isTime(end_offset_ms) || !isTime(duration_ms) ||
    ((start_unix_ms === null) !== (start_offset_ms === null)) || ((end_offset_ms === null) !== (duration_ms === null)) ||
    (end_offset_ms !== null && (start_offset_ms === null || end_offset_ms - start_offset_ms !== duration_ms))) return invalid();
  const wait = kind === "queue" || kind === "approval";
  if (state === "open") {
    if (outcome !== undefined || end_offset_ms !== null || wait !== (start_offset_ms !== null)) return invalid();
  } else if (state === "unknown") {
    if (outcome !== "unknown" || (wait && (start_offset_ms === null || end_offset_ms !== null))) return invalid();
  } else {
    if (!oneOf(outcome, outcomesByKind[kind])) return invalid();
    if (outcome === "not_executed") {
      if (state !== "interrupted" || start_offset_ms !== null || end_offset_ms !== null) return invalid();
    } else if (end_offset_ms === null || state !== (outcome === "cancelled" || outcome === "invalidated" ? "interrupted" : "completed")) return invalid();
  }
  const required: readonly string[] = referencesByKind[kind];
  if (required.some((field) => !isId(item[field])) || ((item.lane_agent_uid === undefined) !== (item.parent_turn_id === undefined))) return invalid();
  const references: Partial<Record<(typeof links)[number], string>> = {};
  for (const field of links) {
    const id = item[field];
    if (id !== undefined) {
      if (!isId(id) || (!required.includes(field) && field !== "lane_agent_uid" && field !== "parent_turn_id" &&
        !(kind === "model" && field === "approval_id"))) return invalid();
      references[field] = id;
    }
  }
  return { turn_id, turn_epoch, segment_id, clock_epoch, kind, state, start_unix_ms, start_offset_ms, end_offset_ms, duration_ms,
    ...(outcome === undefined ? {} : { outcome }), ...references };
}

const embedded = { "queue.state": ["queue"], "approval.requested": ["approval"], "approval.resolved": ["approval"],
  "effect.state": ["model", "compaction", "tool"] } as const;
export function checkedEmbeddedInteractiveTiming(value: unknown, kind: keyof typeof embedded): readonly InteractiveTimingSegment[] | undefined {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length === 0 || value.length > (kind === "approval.requested" ? 2 : 1)) return invalid();
  const items = value.map(checkedInteractiveTiming);
  if (items.some((item) => !oneOf(item.kind, embedded[kind])) || new Set(items.map((item) => item.segment_id)).size !== items.length) return invalid();
  return items;
}

export function validInteractiveTimingUpdate(before: InteractiveTimingSegment, next: InteractiveTimingSegment): boolean {
  const immutable = ["turn_id", "turn_epoch", "clock_epoch", "kind", ...links] as const;
  const clocks = ["start_unix_ms", "start_offset_ms", "end_offset_ms", "duration_ms"] as const;
  // A late physical duration can be observed even though the result remains unknown.
  const observedUnknown = before.end_offset_ms === null && next.end_offset_ms !== null;
  return immutable.every((key) => before[key] === next[key]) &&
    clocks.every((key) => before[key] === null || before[key] === next[key]) &&
    next.state !== "open" && (before.state === "open" || (before.state === "unknown" && (next.state !== "unknown" || observedUnknown)));
}
