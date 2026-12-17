import assert from "node:assert/strict";
import test from "node:test";
import { checkedInteractiveItem, checkedInteractiveLiveSnapshot } from "../src/platform/interactive-items.js";
import { displayInteractiveRows, emptyInteractiveTranscript, hasVisibleInteractivePreview, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveEventPage, type InteractiveEvent } from "../src/platform/interactive-conversation-runtime.js";
const item = { turn_id: "a".repeat(32), turn_epoch: "b".repeat(32), item_id: "c".repeat(32), item_type: "assistant_message" as const, channel: "commentary" as const };
const wireEvent = (sequence: number, kind: string, payload: unknown) => ({ version: 1, sequence, event_id: String(sequence).padStart(32, "0"), kind, payload });
const page = (after: number, events: ReturnType<typeof wireEvent>[], revision = 0, liveItems: unknown[] = []) =>
  checkedInteractiveEventPage({ events, next_sequence: after + events.length, has_more: false, tail_incomplete: false,
    live_revision: revision, live_items: liveItems }, after, 50);
test("typed item replaces a legacy compatibility copy instead of adding a second answer", () => {
  const events: InteractiveEvent[] = [
    { sequence: 1, eventId: "1".repeat(32), kind: "message", payload: { ...item, role: "assistant", message_id: "d".repeat(32), part_index: 0, complete: true, text: "progress", attachmentIds: [] } },
    { sequence: 2, eventId: "2".repeat(32), kind: "item.completed", payload: { ...item, text: "progress" } },
  ];
  const result = mergeInteractiveEvents(emptyInteractiveTranscript(), { events, nextSequence: 2, hasMore: false, tailIncomplete: false, retryAfterMs: null });
  assert.equal(result.rows.length, 1);
  assert.equal(result.rows[0]?.kind, "message");
  if (result.rows[0]?.kind === "message") assert.equal(result.rows[0].message.channel, "commentary");
});
test("reasoning internals do not become a public answer row; an absent channel is not guessed", () => {
  const { channel, ...withoutChannel } = item;
  const payload = { ...withoutChannel, item_type: "reasoning", text: "internal" };
  const result = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, [wireEvent(1, "item.completed", payload)]));
  assert.equal(result.rows.length, 1);
  assert.equal(result.rows[0]?.kind, "reasoning");
  assert.doesNotMatch(JSON.stringify(result.rows), /internal/u);
  assert.equal(checkedInteractiveItem(withoutChannel).channel, undefined);
  assert.throws(() => checkedInteractiveItem({ ...item, channel: "guessed_final" }));
});

test("live revisions replace whole previews and one exact durable multipart item wins", () => {
  const start = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, [wireEvent(1, "item.started", item)], 1, [{ ...item, text: "partial" }]));
  const text = (state: typeof start) => displayInteractiveRows(state).map((row) => row.kind === "message" ? row.message.text : null);
  assert.deepEqual(text(start), ["partial"]);
  assert.equal(start.rows[0]?.kind === "message" && start.rows[0].message.text, "");
  const live = mergeInteractiveEvents(start, page(1, [], 2, [{ ...item, text: "partial output" }]));
  assert.deepEqual(text(live), ["partial output"]);
  assert.equal(mergeInteractiveEvents(live, page(1, [], 1, [{ ...item, text: "stale" }])), live);
  const firstPart = mergeInteractiveEvents(live, page(1, [wireEvent(2, "item.completed", { ...item, text: "durable ", part_index: 0, complete: false })], 2,
    [{ ...item, text: "partial output" }]));
  assert.deepEqual(text(firstPart), ["partial output"]);
  const finished = mergeInteractiveEvents(firstPart, page(2, [wireEvent(3, "item.completed", { ...item, text: "answer", part_index: 1, complete: true })], 2,
    [{ ...item, text: "partial output" }]));
  assert.deepEqual(text(finished), ["durable answer"]);
  assert.equal(finished.rows.length, 1);
  assert.throws(() => mergeInteractiveEvents(firstPart, page(2, [wireEvent(3, "item.completed", { ...item, text: "late", part_index: 2, complete: true })])), /message_gap/u);
  assert.throws(() => checkedInteractiveLiveSnapshot(2, [item, item]));
});

test("only a visible preview of this attempt replaces its waiting indicator", () => {
  const waiting = { turn_id: item.turn_id, turn_epoch: item.turn_epoch, state: "waiting_model" as const, code: null };
  const preview = (text: string) => displayInteractiveRows(mergeInteractiveEvents(emptyInteractiveTranscript(),
    page(0, [], 1, [{ ...item, text }])));
  const visible = preview("current answer");
  assert.equal(hasVisibleInteractivePreview(visible, waiting), true);
  assert.equal(hasVisibleInteractivePreview(visible, { ...waiting, turn_epoch: "e".repeat(32) }), false);
  assert.equal(hasVisibleInteractivePreview(visible, { ...waiting, state: "cancelling" }), false);
  assert.equal(hasVisibleInteractivePreview(visible, { ...waiting, code: "llm.interactive.tool_arguments_repairing" }), false);
  assert.equal(hasVisibleInteractivePreview(preview("  "), waiting), false);
  const completed = mergeInteractiveEvents(emptyInteractiveTranscript(),
    page(0, [wireEvent(1, "item.completed", { ...item, text: "prior commentary" })]));
  assert.equal(hasVisibleInteractivePreview(displayInteractiveRows(completed), waiting), false);
});

test("cleared or restarted live scope never becomes persisted answer text", () => {
  const state = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, [], 9, [{ ...item, text: "not durable" }]));
  assert.equal(displayInteractiveRows(state).length, 1);
  const reset = mergeInteractiveEvents(state, page(0, [], 0));
  assert.equal(reset.live.revision, 0);
  assert.equal(displayInteractiveRows(reset).length, 0);
  const next = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, [], 1, [{ ...item, text: "new scope", turn_id: "d".repeat(32) }]));
  assert.equal(next.rows.length, 0);
  assert.doesNotMatch(JSON.stringify(displayInteractiveRows(next)), /not durable/u);
});

test("typed tool call and result join the same effect row without exposing tool wire data", () => {
  const call = { turn_id: item.turn_id, turn_epoch: item.turn_epoch, item_id: item.item_id, call_id: item.item_id, descriptor_ref: "workbench.test.tool" };
  const effect = { turn_id: call.turn_id, turn_epoch: call.turn_epoch, effect_id: call.call_id, descriptor_ref: call.descriptor_ref };
  const state = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, [
    wireEvent(1, "item.started", { ...call, item_type: "tool_call" }),
    wireEvent(2, "item.completed", { ...call, item_type: "tool_call", arguments: "opaque secret" }),
    wireEvent(3, "tool.state", { ...effect, state: "running" }),
    wireEvent(4, "tool.state", { ...effect, state: "completed" }),
    wireEvent(5, "item.completed", { ...call, item_id: "d".repeat(32), item_type: "tool_result", status: "completed" }),
  ]));
  assert.equal(state.rows.length, 1);
  const row = state.rows[0];
  assert.equal(row?.kind === "tool" ? row.tool.state : null, "completed");
  assert.doesNotMatch(JSON.stringify(state.rows), /opaque secret/u);
});
