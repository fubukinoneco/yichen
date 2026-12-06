import { DesktopRuntimeError } from "./ipc-client.js";

export type InteractiveUsage = Readonly<{
  turn_id: string; turn_epoch: string; step_id: string;
  kind: "model" | "compaction" | "approval_review"; status: "reported" | "unreported" | "unknown";
  approval_id?: string;
  input_tokens: number | null; output_tokens: number | null; total_tokens: number | null;
  cached_input_tokens: number | null; reasoning_output_tokens: number | null;
  elapsed_ms: number | null; first_token_ms?: number | null; decode_ms: number | null;
}>;
const counts = ["input_tokens", "output_tokens", "total_tokens", "cached_input_tokens", "reasoning_output_tokens"] as const;
const times = ["elapsed_ms", "first_token_ms", "decode_ms"] as const;
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.usage_invalid", ""); }

export function checkedInteractiveUsage(value: unknown): InteractiveUsage {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return invalid();
  const item = value as Record<string, unknown>;
  if (["turn_id", "turn_epoch", "step_id"].some((field) => typeof item[field] !== "string" || !/^[0-9a-f]{32}$/u.test(item[field] as string)) ||
      (item.kind !== "model" && item.kind !== "compaction" && item.kind !== "approval_review") ||
      (item.kind === "approval_review"
        ? typeof item.approval_id !== "string" || !/^[0-9a-f]{32}$/u.test(item.approval_id)
        : item.approval_id !== undefined) ||
      (item.status !== "reported" && item.status !== "unreported" && item.status !== "unknown") ||
      [...counts, ...times].some((field) => !(field === "first_token_ms" && item[field] === undefined) &&
        item[field] !== null && (!Number.isSafeInteger(item[field]) || (item[field] as number) < 0)) ||
      ((item.status === "reported") !== counts.some((field) => item[field] !== null))) return invalid();
  return item as InteractiveUsage;
}

export function usageStepKey(value: InteractiveUsage): string {
  return `${value.turn_id}/${value.turn_epoch}/${value.step_id}`;
}

export type InteractiveRequestDuration = Readonly<{
  kind: "model" | "compaction" | "approval_review";
  durationMs: number;
}>;

export function summarizeInteractiveUsage(values: Iterable<InteractiveUsage>,
  durations?: ReadonlyMap<string, InteractiveRequestDuration | null>) {
  const rows = [...values];
  const reported = rows.filter((value) => value.status === "reported");
  const sum = (field: typeof counts[number]) => {
    const known = reported.map((value) => value[field]).filter((value): value is number => value !== null);
    const total = known.reduce((sum, value) => sum + value, 0);
    return { value: known.length > 0 && Number.isSafeInteger(total) ? total : null, complete: rows.length > 0 && known.length === rows.length,
      missing: rows.length - known.length };
  };
  const latest = rows.at(-1);
  function elapsed(row: InteractiveUsage): number | null {
    if (row.elapsed_ms !== null) return row.elapsed_ms;
    const duration = durations?.get(usageStepKey(row));
    return duration?.kind === row.kind ? duration.durationMs : null;
  }
  let elapsedTotal = 0;
  let knownElapsed = 0;
  let latestModel: InteractiveUsage | undefined;
  for (const row of rows) {
    const duration = elapsed(row);
    if (duration !== null) { elapsedTotal += duration; knownElapsed += 1; }
    if (row.kind === "model") latestModel = row;
  }
  const elapsedMs = latest === undefined ? null : elapsed(latest);
  const firstToken = latest?.first_token_ms ?? null;
  const firstTokenMs = firstToken !== null && (elapsedMs === null || firstToken <= elapsedMs) ? firstToken : null;
  function modelSpeed(row: InteractiveUsage) {
    if (row.kind !== "model" || row.status !== "reported" || row.output_tokens === null) return null;
    const total = elapsed(row);
    if (total === null || total <= 0) return null;
    if (row.decode_ms !== null && row.decode_ms > 0 && row.decode_ms <= total)
      return { value: row.output_tokens * 1000 / row.decode_ms, source: "decode" as const };
    return { value: row.output_tokens * 1000 / total, source: "end_to_end" as const };
  }
  let speed: ReturnType<typeof modelSpeed> = null;
  let earlierSpeed = false;
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!;
    speed = modelSpeed(row);
    if (speed !== null) { earlierSpeed = row !== latestModel; break; }
  }
  return { requests: rows.length, compactions: rows.filter((row) => row.kind === "compaction").length,
    reviews: rows.filter((row) => row.kind === "approval_review").length,
    input: sum("input_tokens"), output: sum("output_tokens"), total: sum("total_tokens"),
    cachedInput: sum("cached_input_tokens"), reasoningOutput: sum("reasoning_output_tokens"),
    latestKind: latest?.kind ?? null, latestStatus: latest?.status ?? null,
    elapsedMs, firstTokenMs,
    totalElapsedMs: knownElapsed > 0 && Number.isSafeInteger(elapsedTotal) ? elapsedTotal : null,
    missingElapsed: rows.length - knownElapsed,
    speedSource: speed?.source ?? null, earlierSpeed,
    tokensPerSecond: speed?.value ?? null };
}

