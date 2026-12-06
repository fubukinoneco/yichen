import assert from "node:assert/strict";
import test from "node:test";
import { checkedInteractiveQueue, checkedQueueMutationReceipt, createInteractiveQueueRuntime, type QueueMutation } from "../src/platform/interactive-queue-runtime.js";
import { emptyInteractiveTranscript, hasInteractiveWork, interactiveStopTarget, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
const entry = { entry_id: "a".repeat(32), turn_id: "b".repeat(32), turn_epoch: "c".repeat(32), text: "next", model_option_ref: null, attachment_ids: [] };
test("queue projection rejects duplicate identity and accepts an empty paused queue", () => {
  assert.throws(() => checkedInteractiveQueue({ revision: 1, paused: false, entries: [entry, entry] }));
  assert.deepEqual(checkedInteractiveQueue({ revision: 0, paused: true, entries: [] }), { revision: 0, paused: true, entries: [] });
});
test("empty event reads can update queue state without replaying messages or regressing revision", () => {
  const page = { events: [], nextSequence: 0, hasMore: false, tailIncomplete: false, retryAfterMs: null };
  const state = mergeInteractiveEvents(emptyInteractiveTranscript(), { ...page, queue: { revision: 2, paused: true, entries: [entry] } });
  const older = mergeInteractiveEvents(state, { ...page, queue: { revision: 1, paused: false, entries: [] } });
  assert.equal(older.queue?.revision, 2);
  assert.equal(older.queue?.paused, true);
  assert.equal(older.rows.length, 0);
});
test("mutation verifies original receipt and never repeats an ambiguous request", async () => {
  let calls = 0;
  const runtime = createInteractiveQueueRuntime(async () => { calls += 1; throw new Error("lost"); });
  await assert.rejects(runtime.mutate({ action: "start", request: { project_id: "d".repeat(32), conversation_id: "e".repeat(32),
    request_id: "f".repeat(32), expected_revision: 2 } }), /lost/u);
  assert.equal(calls, 1);
});

test("confirmed queue mutations use the actual prefixed action and the read-only original receipt", async () => {
  const scope = { project_id: "d".repeat(32), conversation_id: "e".repeat(32) };
  const request_id = "f".repeat(32);
  const operation: QueueMutation = { action: "start", request: { ...scope, request_id, expected_revision: 2, entry_id: entry.entry_id } };
  const receipt = { request_id, request_sha256: "a".repeat(64), action: "queue.start", revision: 3, disposition: "accepted",
    turn_id: entry.turn_id, turn_epoch: entry.turn_epoch };
  const calls: unknown[] = [];
  const runtime = createInteractiveQueueRuntime(async (name, command, request) => {
    calls.push({ name, command, request });
    return command.endsWith(".receipt") ? { receipt } : receipt;
  });
  assert.deepEqual(await runtime.mutate(operation), receipt);
  assert.deepEqual(checkedQueueMutationReceipt(operation, await runtime.readReceipt(scope, request_id)), receipt);
  assert.deepEqual(calls[1], { name: "llm_interactive_queue_receipt", command: "llm.interactive.queue.receipt", request: { ...scope, request_id } });
  assert.throws(() => checkedQueueMutationReceipt(operation, { ...receipt, action: "start" }));
  assert.throws(() => checkedQueueMutationReceipt(operation, { ...receipt, revision: 4 }));
});

test("paused pending submissions are idle but a durable activation still keeps the event reader alive", () => {
  const paused = { revision: 1, paused: true, entries: [entry] };
  const turn = { turn_id: entry.turn_id, turn_epoch: entry.turn_epoch };
  const page = { hasMore: false, tailIncomplete: false, retryAfterMs: null };
  const waiting = mergeInteractiveEvents(emptyInteractiveTranscript(), { ...page, nextSequence: 0, events: [], queue: paused });
  assert.equal(hasInteractiveWork(waiting), false);
  const unclaimed = { ...waiting, queue: { ...paused, paused: false } };
  assert.equal(hasInteractiveWork(unclaimed), true, "the reader follows an unpaused queue");
  assert.equal(hasInteractiveWork(unclaimed, false), false, "an unclaimed queue is not a running turn");
  const running = mergeInteractiveEvents(waiting, { ...page, nextSequence: 1, events: [{ sequence: 1, eventId: "1".repeat(32), kind: "queue.state",
    payload: { revision: 2, paused: false, entries: [], activated: turn } }] });
  assert.equal(hasInteractiveWork(running), true);
  assert.deepEqual(interactiveStopTarget(running), { ...turn, state: "queued", code: null });
  assert.equal(interactiveStopTarget({ ...running, queue: paused }), undefined);
  assert.equal(hasInteractiveWork(running, false), true, "an accepted activation still fences another start");
  const ended = mergeInteractiveEvents(running, { ...page, nextSequence: 2, events: [{ sequence: 2, eventId: "2".repeat(32), kind: "turn.state",
    payload: { ...turn, state: "interrupted", code: null } }] });
  assert.equal(hasInteractiveWork(ended), false);
  assert.equal(interactiveStopTarget(ended), undefined);
});
