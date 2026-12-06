import assert from "node:assert/strict";
import test from "node:test";
import { checkedInteractiveUsage, summarizeInteractiveUsage, usageStepKey, type InteractiveUsage } from "../src/platform/interactive-usage.js";
import { checkedInteractiveContext } from "../src/platform/interactive-context.js";
import { emptyInteractiveTranscript, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { interactiveContextMetrics } from "../src/modules/conversation/interactive-context-metrics.js";
const fact: InteractiveUsage = { turn_id: "a".repeat(32), turn_epoch: "b".repeat(32), step_id: "c".repeat(32), kind: "model", status: "reported",
  input_tokens: 10, output_tokens: 5, total_tokens: 15, cached_input_tokens: null, reasoning_output_tokens: null,
  elapsed_ms: 1000, first_token_ms: null, decode_ms: null };
test("absent usage is unknown, zero remains zero, estimates are not mislabeled as decode timing", () => {
  assert.equal(summarizeInteractiveUsage([]).total.value, null);
  assert.equal(summarizeInteractiveUsage([fact]).tokensPerSecond, 5);
  assert.equal(summarizeInteractiveUsage([fact]).speedSource, "end_to_end");
  assert.equal(summarizeInteractiveUsage([{ ...fact, total_tokens: 0 }]).total.value, 0);
  const partial = summarizeInteractiveUsage([fact, { ...fact, status: "unreported", total_tokens: null }]);
  assert.deepEqual(partial.total, { value: 15, complete: false, missing: 1 });
  assert.equal(summarizeInteractiveUsage([{ ...fact, first_token_ms: 18 }]).speedSource, "end_to_end");
  assert.equal(summarizeInteractiveUsage([{ ...fact, first_token_ms: 1_000 }]).tokensPerSecond, 5);
  assert.equal(summarizeInteractiveUsage([{ ...fact, first_token_ms: 18, decode_ms: 200 }]).tokensPerSecond, 25);
  assert.equal(summarizeInteractiveUsage([{ ...fact, first_token_ms: 18, decode_ms: 0 }]).speedSource, "end_to_end");
});
test("a completed matching request span fills missing elapsed but never invents first-event time", () => {
  const row = { ...fact, elapsed_ms: null, output_tokens: 2_196 };
  const report = summarizeInteractiveUsage([row], new Map([[usageStepKey(row), { kind: "model", durationMs: 56_192 }]]));
  assert.equal(report.elapsedMs, 56_192);
  assert.equal(report.firstTokenMs, null);
  assert.equal(report.speedSource, "end_to_end");
  assert.equal(report.tokensPerSecond?.toFixed(1), "39.1");
  assert.equal(summarizeInteractiveUsage([row], new Map([[usageStepKey(row), { kind: "compaction", durationMs: 56_192 }]])).elapsedMs, null);
  assert.equal(summarizeInteractiveUsage([row], new Map([[usageStepKey(row), null]])).tokensPerSecond, null);
});

test("first-chunk latency belongs to the latest request and preserves recorded zero without imputing missing timing", () => {
  const measured = { ...fact, first_token_ms: 700 };
  const next = { ...fact, step_id: "d".repeat(32), kind: "compaction" as const };
  assert.equal(summarizeInteractiveUsage([measured]).firstTokenMs, 700);
  assert.equal(summarizeInteractiveUsage([measured, next]).firstTokenMs, null);
  assert.equal(summarizeInteractiveUsage([measured, { ...next, first_token_ms: 0 }]).firstTokenMs, 0);
  assert.equal(summarizeInteractiveUsage([{ ...measured, elapsed_ms: null }]).firstTokenMs, 700);
  assert.equal(summarizeInteractiveUsage([{ ...measured, elapsed_ms: 699 }]).firstTokenMs, null);
});

test("an unreported model failure leaves the last computable rate visible without mixing request measurements", () => {
  const failure = { ...fact, step_id: "d".repeat(32), status: "unreported" as const,
    input_tokens: null, output_tokens: null, total_tokens: null, elapsed_ms: null };
  const report = summarizeInteractiveUsage([fact, failure], new Map([[usageStepKey(failure), { kind: "model", durationMs: 188_051 }]]));
  assert.equal(report.elapsedMs, 188_051);
  assert.equal(report.tokensPerSecond, 5);
  assert.equal(report.speedSource, "end_to_end");
  assert.equal(report.earlierSpeed, true);
  assert.equal(summarizeInteractiveUsage([failure]).tokensPerSecond, null);
});

test("shared context metrics keep a compatibility budget distinct from window and use only matching normal model usage", () => {
  const context = { turn_id: fact.turn_id, turn_epoch: fact.turn_epoch, input_tokens: null, media_tokens: 0, window_tokens: null,
    input_limit_tokens: 27_033, output_reserve_tokens: 2_560, soft_limit_tokens: 24_329,
    source: "compatibility_estimate", window_source: "unknown" };
  const rows = [{ ...fact, input_tokens: 23_979 }, { ...fact, kind: "compaction" as const, input_tokens: 24_000 },
    { ...fact, turn_epoch: "e".repeat(32), input_tokens: 25_000 }];
  const partial = interactiveContextMetrics(context, rows);
  assert.equal(partial.window, null);
  assert.equal(partial.usedPercent, null);
  assert.equal(partial.remainingInput, 3_054);
  assert.equal(partial.inputDisplay, "23,979 tokens（渠道报告）");
  const known = interactiveContextMetrics({ ...context, window_tokens: 100_000, input_tokens: 12_345 }, rows);
  assert.equal(known.inputDisplay, "约 12,345 tokens");
  assert.equal(known.remaining, 87_655);
  assert.equal(known.usedPercent, 12);
  const deepseek = interactiveContextMetrics({ ...context, window_tokens: 512_000, input_limit_tokens: 483_840,
    input_tokens: 22_415, window_source: "official_deepseek_model_spec" }, []);
  assert.equal(deepseek.remaining, 489_585);
  assert.equal(deepseek.remainingInput, 461_425);
  assert.equal(deepseek.usedPercent, 4);
});

test("the 512k conversation window remains separate from the last turn's route cap and input budget", () => {
  const raw = { turn_id: fact.turn_id, turn_epoch: fact.turn_epoch, window_tokens: 64_000, input_tokens: 22_693, media_tokens: 0,
    input_limit_tokens: 58_240, output_reserve_tokens: 2_560, soft_limit_tokens: 52_416,
    source: "compatibility_estimate", window_source: "configured_context_window" };
  const capacity = { conversation_window_tokens: 512_000, channel_window_tokens: 64_000, channel_window_source: "configured_context_window" };
  const context = checkedInteractiveContext({ ...raw, ...capacity });
  assert.deepEqual(context.capacity, { ...capacity, input_limit_tokens: 58_240 });
  const metrics = interactiveContextMetrics(context, []);
  assert.equal(metrics.window, 512_000);
  assert.equal(metrics.remainingInput, 35_547);
  assert.equal(metrics.usedPercent, 4);
  assert.equal(checkedInteractiveContext(raw).capacity, undefined);
  assert.throws(() => checkedInteractiveContext({ ...raw, ...capacity, channel_window_tokens: 23_000 }));
  assert.throws(() => checkedInteractiveContext({ ...raw, conversation_window_tokens: 512_000 }));
});
test("a repeated request usage updates one ledger entry", () => {
  const event = (sequence: number, total: number) => ({ sequence, eventId: String(sequence).repeat(32), kind: "model.usage" as const,
    payload: { ...fact, total_tokens: total } });
  const result = mergeInteractiveEvents(emptyInteractiveTranscript(), { events: [event(1, 15), event(2, 20)],
    nextSequence: 2, hasMore: false, tailIncomplete: false, retryAfterMs: null });
  assert.equal(result.usage.size, 1);
  assert.equal(summarizeInteractiveUsage(result.usage.values()).total.value, 20);
});
test("invalid numeric facts fail closed", () => {
  for (const value of [-1, NaN, Infinity, 1.5, "10", undefined]) assert.throws(() => checkedInteractiveUsage({ ...fact, input_tokens: value }));
  assert.deepEqual(checkedInteractiveUsage(fact), fact);
});

test("late attempt updates retain latest physical request order and preserve missing timing coverage", () => {
  const two = { ...fact, step_id: "d".repeat(32), kind: "compaction" as const, status: "unknown" as const,
    input_tokens: null, output_tokens: null, total_tokens: null, elapsed_ms: null };
  const events = [fact, two, { ...fact, input_tokens: 12, total_tokens: 17, cached_input_tokens: 3, reasoning_output_tokens: 1 }].map((payload, index) => ({
    sequence: index + 1, eventId: String(index + 1).repeat(32), kind: "model.usage" as const, payload,
  }));
  const state = mergeInteractiveEvents(emptyInteractiveTranscript(), { events, nextSequence: 3, hasMore: false, tailIncomplete: false, retryAfterMs: null });
  const summary = summarizeInteractiveUsage(state.usage.values());
  assert.equal(summary.requests, 2);
  assert.equal(summary.latestKind, "compaction");
  assert.equal(summary.latestStatus, "unknown");
  assert.deepEqual(summary.cachedInput, { value: 3, complete: false, missing: 1 });
  assert.equal(summary.totalElapsedMs, 1000);
  assert.equal(summary.missingElapsed, 1);
});
