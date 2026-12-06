import type { InteractiveTimingSegment } from "../../platform/interactive-timing.js";
import { usageStepKey, type InteractiveUsage } from "../../platform/interactive-usage.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { interactiveTurnKey } from "./interactive-transcript.js";

export type InteractiveTimelineRound = Readonly<{
  key: string; number: number; segments: readonly InteractiveTimingSegment[]; legacy: readonly InteractiveUsage[];
}>;

export function interactiveTimelineRounds({ turns, timing, usage }: Pick<InteractiveInspectorProjection, "turns" | "timing" | "usage">): readonly InteractiveTimelineRound[] {
  const rounds = new Map<string, { key: string; number: number; segments: InteractiveTimingSegment[]; legacy: InteractiveUsage[] }>();
  function get(key: string) {
    let round = rounds.get(key);
    if (round === undefined) { round = { key, number: rounds.size + 1, segments: [], legacy: [] }; rounds.set(key, round); }
    return round;
  }
  for (const key of turns.keys()) get(key);
  const measuredSteps = new Set<string>();
  for (const segment of timing.values()) {
    const key = interactiveTurnKey(segment);
    get(key).segments.push(segment);
    if (segment.model_step_id !== undefined && segment.outcome !== "not_executed") measuredSteps.add(key + "/" + segment.model_step_id);
  }
  for (const record of usage.values()) {
    if (!measuredSteps.has(usageStepKey(record))) get(interactiveTurnKey(record)).legacy.push(record);
  }
  return [...rounds.values()];
}

export function interactiveTimelineRange(segments: readonly InteractiveTimingSegment[]): ReadonlyMap<string, Readonly<{ start: number; end: number }>> {
  const ranges = new Map<string, { start: number; end: number }>();
  for (const segment of segments) {
    const { start_offset_ms: start, end_offset_ms: end, clock_epoch: epoch } = segment;
    if (start === null || end === null) continue;
    const before = ranges.get(epoch);
    ranges.set(epoch, before === undefined ? { start, end } : { start: Math.min(start, before.start), end: Math.max(end, before.end) });
  }
  return ranges;
}

export function interactiveTimelineBar(segment: InteractiveTimingSegment, ranges: ReturnType<typeof interactiveTimelineRange>) {
  const { start_offset_ms: start, end_offset_ms: end } = segment;
  const range = ranges.get(segment.clock_epoch);
  if (start === null || end === null || range === undefined) return null;
  const extent = range.end - range.start;
  if (extent === 0) return { left: 0, width: 0 };
  return { left: (start - range.start) * 100 / extent, width: (end - start) * 100 / extent };
}
