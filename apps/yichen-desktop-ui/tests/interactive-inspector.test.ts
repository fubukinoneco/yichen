import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { checkedInteractiveEventPage, createInteractiveConversationRuntime, type InteractiveHistoryPage } from "../src/platform/interactive-conversation-runtime.js";
import { backupExportUnconfirmed, checkedBackupExport, checkedBackupPage, checkedProjectUsage } from "../src/platform/interactive-inspector-runtime.js";
import { checkedInteractiveTiming } from "../src/platform/interactive-timing.js";
import { checkedInteractiveUsage, summarizeInteractiveUsage } from "../src/platform/interactive-usage.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { interactiveTimelineBar, interactiveTimelineRange, interactiveTimelineRounds } from "../src/modules/conversation/interactive-timeline-data.js";
import { InteractiveTimeline } from "../src/modules/conversation/interactive-timeline.js";
import { displayInteractiveRows, emptyInteractiveTranscript, hasNoInteractiveReceiptAtTail, mergeInteractiveEventPages, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { publicInteractivePlan } from "../src/modules/conversation/interactive-plan.js";
import { interactiveMessageWindow, interactiveRecordWindow } from "../src/modules/conversation/interactive-message-window.js";
import { createInteractiveEventReader } from "../src/modules/conversation/interactive-event-reader.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2) };
const turn = { turn_id: id(3), turn_epoch: id(4) };
const marker = { ...turn, segment_id: id(5), clock_epoch: id(6), kind: "model", state: "open", model_step_id: id(7),
  start_unix_ms: null, start_offset_ms: null, end_offset_ms: null, duration_ms: null };
const closed = { ...marker, start_unix_ms: 1_750_000_000_000, start_offset_ms: 20, end_offset_ms: 120, duration_ms: 100,
  outcome: "succeeded", state: "completed" };
const review = { ...turn, step_id: id(7), approval_id: id(8), kind: "approval_review", status: "reported",
  input_tokens: 2, output_tokens: 3, total_tokens: 5, cached_input_tokens: null, reasoning_output_tokens: null,
  elapsed_ms: 100, first_token_ms: 5, decode_ms: null };
const event = (sequence: number, kind: string, payload: object) => ({ version: 1, sequence, event_id: id(sequence), kind, payload });
function page(after: number, ...events: ReturnType<typeof event>[]) {
  return checkedInteractiveEventPage({ events, next_sequence: after + events.length, has_more: false, tail_incomplete: false }, after, 50);
}

test("batched history preserves per-page facts and cursor fences while only the selected rows get a live overlay", () => {
  const firstMessage = { ...turn, item_id: id(62), item_type: "assistant_message", channel: "final_answer" } as const;
  const secondMessage = { ...firstMessage, item_id: id(63) };
  const active = { ...turn, effect_id: id(64), state: "running", descriptor_ref: "workbench.test.read" };
  const pages = [
    { ...page(0, event(1, "turn.state", { ...turn, state: "waiting_tool" }), event(2, "item.started", firstMessage),
      event(3, "tool.state", active)), hasMore: true, queue: { revision: 7, paused: true, entries: [] },
      live: { revision: 3, items: [{ ...firstMessage, text: "older snapshot" }] } } as const,
    { ...page(3, event(4, "item.completed", { ...firstMessage, text: "durable", part_index: 0, complete: true }),
      event(5, "item.started", secondMessage), event(6, "model.usage", review)), queue: { revision: 5, paused: false, entries: [] },
      live: { revision: 4, items: [{ ...firstMessage, text: "stale duplicate" }, { ...secondMessage, text: "current snapshot" }] } } as const,
  ] as const;
  const initial = emptyInteractiveTranscript();
  const batched = mergeInteractiveEventPages(initial, pages);
  assert.deepEqual(batched, pages.reduce(mergeInteractiveEvents, initial));
  assert.equal(batched.activeTools.size, 1);
  assert.equal(batched.queue?.revision, 7);
  assert.equal(batched.usage.size, 1);
  assert.throws(() => mergeInteractiveEventPages(initial, [pages[0], { ...pages[1], nextSequence: 7 }]), /event_gap/u);
  assert.equal(initial.cursor, 0);
  assert.deepEqual(displayInteractiveRows(batched, 0, 1).map((row) => row.kind === "message" ? row.message.text : null), ["durable"]);
  assert.deepEqual(displayInteractiveRows(batched, 2, 3).map((row) => row.kind === "message" ? row.message.text : null), ["current snapshot"]);
  assert.deepEqual(displayInteractiveRows(batched, 2, 3, false).map((row) => row.kind === "message" ? row.message.text : null), [""]);
  const ended = mergeInteractiveEvents(batched, page(6, event(7, "turn.state", { ...turn, state: "unknown" })));
  assert.equal(ended.activeTools.size, 0);
  assert.equal(ended.rowIndexes.get("tool/" + turn.turn_id + "/" + turn.turn_epoch + "/" + active.effect_id), 1);
  assert.deepEqual(ended.rows.slice(0, -1), batched.rows);
  assert.equal(ended.rows.at(-1)?.kind, "turn_issue", "the authoritative unknown turn remains visible");
});

test("long message windows are bounded and locate old records without a new read", () => {
  assert.deepEqual(interactiveMessageWindow(360, null), { start: 280, end: 360 });
  assert.deepEqual(interactiveMessageWindow(360, 280), { start: 200, end: 280 });
  assert.deepEqual(interactiveMessageWindow(720, 280), { start: 200, end: 280 });
  for (const index of [0, 40, 200, 350, 359]) {
    const view = interactiveMessageWindow(360, interactiveRecordWindow(360, index));
    assert(view.start <= index && index < view.end);
    assert(view.end - view.start <= 80);
  }
});

test("an incomplete tail does not hide verified earlier pages or restart the active poll", { timeout: 3000 }, async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: globalThis });
  let projected = emptyInteractiveTranscript();
  const requests: Array<{ cursor: number; wait: number | undefined }> = [];
  const pages = [
    { ...page(0, event(1, "turn.state", { ...turn, state: "waiting_tool" })), hasMore: true, tailIncomplete: true },
    { ...page(1, event(2, "model.usage", review)), tailIncomplete: true },
  ];
  let complete: () => void = () => undefined;
  let fail: (cause: unknown) => void = () => undefined;
  const done = new Promise<void>((resolve, reject) => { complete = resolve; fail = reject; });
  const reader = createInteractiveEventReader({
    scope, read: () => projected,
    runtime: { async readEvents(_scope, cursor, _limit, wait) {
      requests.push({ cursor, wait });
      const next = pages[cursor];
      if (next === undefined) throw new Error("uncertain tail unexpectedly polled");
      return next;
    } },
    onBatch(next) { projected = next; if (!next.hasMore) complete(); },
    onError: (code) => fail(new Error(code)),
    onStart() {},
  });
  try {
    reader.setVisible(true);
    await done;
    assert.equal(projected.cursor, 2);
    assert.equal(projected.tailIncomplete, true);
    assert.equal(projected.usage.size, 1);
    await new Promise((settle) => setTimeout(settle, 280));
    assert.deepEqual(requests, [{ cursor: 0, wait: 0 }, { cursor: 1, wait: 0 }]);
  } finally {
    reader.close();
    if (previous === undefined) Reflect.deleteProperty(globalThis, "window");
    else Object.defineProperty(globalThis, "window", previous);
  }
});

test("a new truncation found while reading older rows withdraws receipt proof and ignores a stale follow", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: globalThis });
  let projected = emptyInteractiveTranscript();
  const requestId = id(88);
  const state = { activeTurns: [], approvals: [], compacting: false, receipts: new Map([[requestId, { receipt: null, missing: true }]]) };
  const latestPage = page(1, event(2, "model.usage", review));
  let release: ((value: InteractiveHistoryPage) => void) | undefined;
  const reader = createInteractiveEventReader({
    scope, ownerEpoch: 1, read: () => projected, readReceiptIds: () => [requestId],
    runtime: {
      readEvents() { return assert.fail("native reader used the legacy cursor"); },
      async readHistory(_scope, _epoch, request) {
        if (request.mode === "preview") return { startSequence: 1, page: latestPage };
        if (request.mode === "current") return { startSequence: 1, page: { ...latestPage, canContinue: true }, state };
        if (request.mode === "before") {
          assert.equal(request.sequence, 2);
          return { startSequence: 0, page: { ...page(0, event(1, "turn.state", { ...turn, state: "waiting_tool" })), tailIncomplete: true } };
        }
        return new Promise((resolve) => { release = resolve; });
      },
    },
    onBatch(next) { projected = next; },
    onOlder(next) { projected = next; },
    onError: (code) => assert.fail(code),
    onStart() {},
  });
  try {
    reader.setVisible(true);
    await Promise.resolve();
    context.mock.timers.tick(16);
    await Promise.resolve();
    assert.equal(projected.canContinue, true);
    assert.equal(hasNoInteractiveReceiptAtTail(projected, requestId), true);
    reader.refresh();
    await reader.readOlder();
    assert.equal(projected.history?.startSequence, 0);
    assert.equal(projected.tailIncomplete, true);
    assert.equal(projected.canContinue, false);
    assert.equal(hasNoInteractiveReceiptAtTail(projected, requestId), false);
    assert(release !== undefined);
    release({ startSequence: 2, page: { ...page(2), canContinue: true }, state });
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(projected.tailIncomplete, true);
    assert.equal(hasNoInteractiveReceiptAtTail(projected, requestId), false);
  } finally {
    reader.close();
    if (previous === undefined) Reflect.deleteProperty(globalThis, "window");
    else Object.defineProperty(globalThis, "window", previous);
  }
});

test("a visible idle session discovers a native caller's approval without unnecessary renders", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: globalThis });
  const approvalId = id(202);
  const arrived = page(0, event(1, "turn.state", { ...turn, state: "waiting_approval" }),
    event(2, "approval.requested", { ...turn, approval_id: approvalId, action_sha256: "a".repeat(64),
      permission_revision: "b".repeat(64), action: "tool", mode: "user_approval", ref: "workbench.fixture.read",
      expires_at_unix_ms: 1_800_000_000_000, preview: { operation: "read" } }));
  let projected = emptyInteractiveTranscript();
  let calls = 0, updates = 0;
  const reader = createInteractiveEventReader({
    scope, read: () => projected,
    runtime: { async readEvents(_scope, cursor) {
      assert.equal(cursor, 0);
      return ++calls === 3 ? arrived : page(0);
    } },
    onBatch(next) { updates += 1; projected = next; },
    onError: (code) => assert.fail(code),
    onStart() {},
  });
  try {
    reader.setVisible(true);
    await Promise.resolve();
    assert.equal(updates, 1);
    context.mock.timers.tick(2_000);
    await Promise.resolve();
    assert.equal(calls, 2);
    assert.equal(updates, 1);
    context.mock.timers.tick(2_000);
    await Promise.resolve();
    assert.equal(projected.approvals.get(approvalId)?.mode, "user_approval");
    assert.equal(updates, 2);
    reader.setVisible(false);
    context.mock.timers.tick(10_000);
    await Promise.resolve();
    assert.equal(calls, 3);
  } finally {
    reader.close();
    if (previous === undefined) Reflect.deleteProperty(globalThis, "window");
    else Object.defineProperty(globalThis, "window", previous);
  }
});

test("readiness recovery is bounded, visible-only, and never retries an authorization failure", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: globalThis });
  const failures = [
    { code: "llm.workbench.not_ready", count: 5, hide: false },
    { code: "llm.workbench.runtime_unavailable", count: 1, hide: true },
    { code: "llm.interactive.scope_denied", count: 1, hide: false },
  ];
  try {
    for (const { code, count, hide } of failures) {
      const errors: string[] = [];
      const reader = createInteractiveEventReader({
        scope, read: emptyInteractiveTranscript,
        runtime: { async readEvents(target, cursor, _limit, wait) {
          assert.deepEqual(target, scope);
          assert.equal(cursor, 0);
          assert.equal(wait, 0);
          throw new DesktopRuntimeError(code, "");
        } },
        onBatch: () => assert.fail("a rejected read must not publish"),
        onError: (error) => errors.push(error),
        onStart() {},
      });
      try {
        reader.setVisible(true);
        await Promise.resolve();
        if (hide) reader.setVisible(false);
        for (const delay of [500, 1_500, 3_000, 6_000, 30_000]) {
          context.mock.timers.tick(delay);
          await Promise.resolve();
        }
        assert.deepEqual(errors, Array.from({ length: count }, () => code));
      } finally {
        reader.close();
      }
    }
  } finally {
    if (previous === undefined) Reflect.deleteProperty(globalThis, "window");
    else Object.defineProperty(globalThis, "window", previous);
  }
});

test("atomic and direct timing frames update one segment without creating extra transcript or ledger rows", () => {
  const initial = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "turn.state", { ...turn, state: "waiting_model" }),
    event(2, "effect.state", { ...turn, timing: [{ ...marker, approval_id: review.approval_id }] })));
  assert.equal(initial.timing.size, 1);
  assert.equal(initial.usage.size, 0);
  assert.equal(interactiveTimelineBar(checkedInteractiveTiming(marker), interactiveTimelineRange([])), null);
  const finished = mergeInteractiveEvents(initial, page(2,
    event(3, "timing.segment", { ...closed, approval_id: review.approval_id }), event(4, "model.usage", review)));
  assert.equal(finished.timing.size, 1);
  assert.equal(finished.timing.get(marker.segment_id)?.duration_ms, 100);
  assert.equal(finished.rows.length, 0);
  const conflict = mergeInteractiveEvents(initial, page(2, event(3, "timing.segment", { ...closed, approval_id: id(50) })));
  assert.equal(conflict.inspectorIncomplete, true);
  assert.equal(conflict.timing, initial.timing, "an update cannot change the linked approval");
  assert.equal(conflict.cursor, 3, "only the inspector observation is dropped");
  assert.equal(interactiveTimelineRounds(finished)[0]?.legacy.length, 0, "a physical step is not shown twice");
  assert.deepEqual(summarizeInteractiveUsage(finished.usage.values()).total, { value: 5, complete: true, missing: 0 });
  assert.equal(summarizeInteractiveUsage(finished.usage.values()).reviews, 1);
  const unrelated = mergeInteractiveEvents(finished, page(4, event(5, "unrelated", {})));
  assert.equal(unrelated.usage, finished.usage);
  assert.equal(unrelated.timing, finished.timing);
  assert.equal(unrelated.turns, finished.turns);
  const hidden = mergeInteractiveEvents(unrelated, page(5, event(6, "timing.segment", {}),
    event(7, "timing.segment", { ...marker, segment_id: id(35), lane_agent_uid: id(36), parent_turn_id: id(37) })));
  assert.equal(hidden.cursor, 7);
  assert.equal(hidden.timing, unrelated.timing, "redacted and child lanes do not turn into root timings");
  const tool = checkedInteractiveTiming({ ...closed, segment_id: id(21), kind: "tool", model_step_id: undefined,
    tool_effect_id: id(22), tool_attempt_id: id(23), start_offset_ms: 40, end_offset_ms: 90, duration_ms: 50 });
  const nextClock = checkedInteractiveTiming({ ...closed, segment_id: id(24), clock_epoch: id(25), start_offset_ms: 900, end_offset_ms: 1000 });
  const ranges = interactiveTimelineRange([checkedInteractiveTiming(closed), tool, nextClock]);
  assert.deepEqual(interactiveTimelineBar(tool, ranges), { left: 20, width: 50 });
  assert.deepEqual(interactiveTimelineBar(nextClock, ranges), { left: 0, width: 100 });
});

test("legacy request elapsed stays list-only and unavailable, interrupted and zero intervals are distinct", () => {
  const legacy = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "model.usage", review)));
  assert.equal(interactiveTimelineRounds(legacy)[0]?.legacy[0]?.elapsed_ms, 100);
  assert.equal(interactiveTimelineRounds(legacy)[0]?.segments.length, 0);
  assert.equal(summarizeInteractiveUsage(legacy.usage.values()).tokensPerSecond, null);
  const unknown = checkedInteractiveTiming({ ...marker, state: "unknown", outcome: "unknown" });
  const skipped = checkedInteractiveTiming({ ...marker, state: "interrupted", outcome: "not_executed" });
  const zero = checkedInteractiveTiming({ ...closed, end_offset_ms: 20, duration_ms: 0 });
  const ranges = interactiveTimelineRange([unknown, skipped, zero]);
  assert.equal(interactiveTimelineBar(unknown, ranges), null);
  assert.equal(interactiveTimelineBar(skipped, ranges), null);
  assert.deepEqual(interactiveTimelineBar(zero, ranges), { left: 0, width: 0 });
  for (const invalid of [
    { ...closed, duration_ms: 0 }, { ...marker, outcome: "succeeded" }, { ...marker, model_step_id: null },
    { ...marker, state: "completed", outcome: "not_executed" }, { ...closed, state: "unknown" },
    { ...marker, lane_agent_uid: id(44) }, { ...marker, kind: "queue", queue_entry_id: id(46), model_step_id: undefined },
  ]) assert.throws(() => checkedInteractiveTiming(invalid));
  const queue = mergeInteractiveEvents(emptyInteractiveTranscript(),
    page(0, event(1, "queue.state", { revision: 0, paused: false, entries: [], timing: [marker] })));
  assert.deepEqual(queue.queue, { revision: 0, paused: false, entries: [] });
  assert.equal(queue.inspectorIncomplete, true);
  assert.throws(() => checkedInteractiveUsage({ ...review, approval_id: null }));
});

test("optional inspector data never stands in for a missing or invalid authoritative event", () => {
  const approval = { ...turn, approval_id: id(78), action_sha256: "a".repeat(64), permission_revision: "b".repeat(64),
    action: "tool", mode: "user_approval", ref: "workbench.fixture.read", expires_at_unix_ms: 1_800_000_000_000, preview: {} };
  const merged = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "model.usage", {}),
    event(2, "context.state", {}),
    event(3, "timing.segment", { duration_ms: 42 }),
    event(4, "approval.requested", { ...approval, timing: [{}] }),
    event(5, "turn.state", { ...turn, state: "waiting_approval" })));
  assert.equal(merged.inspectorIncomplete, true);
  assert.equal(merged.tailIncomplete, false);
  assert.equal(merged.cursor, 5);
  assert.equal(merged.usage.size, 0);
  assert.equal(merged.context, undefined);
  assert.equal(merged.timing.size, 0);
  assert.equal(merged.approvals.get(approval.approval_id)?.action_sha256, approval.action_sha256);
  assert.equal([...merged.turns.values()][0]?.state, "waiting_approval");

  const code = (error: unknown) => error instanceof DesktopRuntimeError && error.code === "llm.interactive.response_unconfirmed";
  assert.throws(() => page(0, event(2, "model.usage", {})), code, "non-contiguous sequence is not an optional loss");
  assert.throws(() => page(0, event(1, "turn.command", {})), code, "invalid receipt remains fail-closed");
  assert.throws(() => page(0, event(1, "approval.requested", { ...approval, action_sha256: "", timing: [{}] })), code);
  assert.throws(() => page(0, event(1, "queue.state", { revision: -1, paused: false, entries: [], timing: [marker] })));
});

test("late timing can give an unknown request a physical duration without proving its outcome", () => {
  const unknown = { ...marker, state: "unknown", outcome: "unknown" };
  const measured = { ...closed, state: "unknown", outcome: "unknown" };
  const history = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "timing.segment", marker), event(2, "timing.segment", unknown), event(3, "timing.segment", measured)));
  assert.equal(history.inspectorIncomplete, false);
  assert.equal(history.timing.get(marker.segment_id)?.state, "unknown");
  assert.equal(history.timing.get(marker.segment_id)?.duration_ms, 100);
  assert.equal(history.requestDurations.size, 0, "an unknown observation does not settle request usage");
});

test("timeline offsets are per turn and clock and retain the earlier origin when rows are paginated", () => {
  const first = 4_106_944;
  const events = Array.from({ length: 33 }, (_, index) => event(index + 1, "timing.segment", { ...closed,
    segment_id: id(100 + index), model_step_id: id(200 + index), start_unix_ms: closed.start_unix_ms + index * 100,
    start_offset_ms: first + index * 100, end_offset_ms: first + index * 100 + 100 }));
  events.push(event(34, "timing.segment", { ...closed, segment_id: id(134), model_step_id: id(234), clock_epoch: id(58),
    start_offset_ms: 900, end_offset_ms: 1000 }));
  const transcript = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, ...events));
  const markup = renderToStaticMarkup(createElement(InteractiveTimeline, { projection: {
    ...transcript, coverage: "current", openRecord: () => false,
  }, onToolOpened() {} }));
  const offsets = [...markup.matchAll(/data-time-offset="true"[^>]*>\+([\d.]+) 秒/gu)].map((match) => match[1]);
  assert.equal(offsets.length, 32);
  assert.equal(offsets[0], "0.2", "the first two hidden records still define the origin and scale");
  assert.equal(offsets[30], "3.2");
  assert.equal(offsets[31], "0", "a restarted process has its own clock origin");
  assert.match(markup, /interactive-timeline__state">0\.1 秒/u, "physical duration is unchanged");
});

test("only the latest closed top-level public assistant plan in the current turn is referenced", () => {
  const fence = String.fromCharCode(96).repeat(3);
  const plan = (text: string) => fence + "plan\n" + text + "\n" + fence;
  assert.equal(publicInteractivePlan(plan("早期") + "\n\n" + plan("最新")), "最新");
  for (const text of ["自然语言中的计划", fence + "plan\n未闭合", "> " + plan("引用").replaceAll("\n", "\n> "),
    "- " + plan("嵌套").replaceAll("\n", "\n  "), plan("不是结束").slice(0, -3) + fence + "extra",
    "````plan\n短闭合\n" + fence, "~~~plan\n不是公开约定\n~~~"]) assert.equal(publicInteractivePlan(text), undefined);
  const item = { ...turn, item_id: id(71), item_type: "assistant_message", channel: "commentary" };
  const first = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "item.completed", { ...turn, item_id: id(72), item_type: "user_message", text: plan("用户"), part_index: 0, complete: true }),
    event(2, "item.started", item),
    event(3, "item.completed", { ...item, text: fence + "plan\n真实公开", part_index: 0, complete: false })));
  assert.equal(first.plans.size, 0);
  const finalized = mergeInteractiveEvents(first, page(3, event(4, "item.completed", { ...item, text: "\n" + fence, part_index: 1, complete: true }),
    event(5, "item.completed", { ...item, item_id: id(73), channel: "final_answer", text: "普通最终答复", part_index: 0, complete: true })));
  assert.equal(finalized.plans.size, 1);
  assert.match(finalized.plans.values().next().value?.rowKey ?? "", /message/u);
  assert.equal(finalized.plans.values().next().value?.text, "真实公开");
});

const fields = { input_tokens: 2, output_tokens: 3, total_tokens: 5, cached_input_tokens: 0, reasoning_output_tokens: null };
const project = { project_id: scope.project_id, totals: fields, partial: true,
  coverage: { input_tokens: 1, output_tokens: 1, total_tokens: 1, cached_input_tokens: 1, reasoning_output_tokens: 0 },
  requests: { total: 2, reported: 1, unreported: 0, unknown: 1, model: 1, compaction: 0, approval_review: 1 },
  sources: { live: 1, retired: 1, incomplete: 1 } };
const backup = { backup_ref: "e".repeat(64), original_sha256: "f".repeat(64), size_bytes: 0,
  relative_file: "docs/test.txt", saved_at_unix_ms: 1_750_000_000_000 };

test("project usage is scope and coverage checked; backup DTO strips unexposed fields and rejects stale paging or invalid replies", () => {
  assert.deepEqual(checkedProjectUsage(project, scope.project_id), project);
  assert.equal(checkedProjectUsage({ ...project, totals: { ...fields, total_tokens: null } }, scope.project_id).totals.total_tokens, null);
  assert.throws(() => checkedProjectUsage(project, id(10)));
  assert.throws(() => checkedProjectUsage({ ...project, requests: { ...project.requests, unknown: 0 } }, scope.project_id));
  assert.throws(() => checkedProjectUsage({ ...project, coverage: { ...project.coverage, total_tokens: 2 } }, scope.project_id));
  assert.deepEqual(checkedBackupPage({ backups: [{ ...backup, bytes_base64: "hidden", path: "hidden" }], next_before: null }).backups, [backup]);
  assert.throws(() => checkedBackupPage({ backups: [backup], next_before: backup.backup_ref }, backup.backup_ref));
  assert.throws(() => checkedBackupPage({ backups: [{ ...backup, relative_file: "../other.txt" }], next_before: null }));
  assert.throws(() => checkedBackupExport({ request_id: id(51), status: "saved", display_name: "C:\\saved", size_bytes: 0 }, id(51)));
  assert.equal(checkedBackupExport({ request_id: id(51), status: "cancelled" }, id(51)).status, "cancelled");
  assert(backupExportUnconfirmed(new DesktopRuntimeError("conversation.framework.engineering_backup_export_unknown", "")));
  assert(!backupExportUnconfirmed(new DesktopRuntimeError("conversation.framework.engineering_backup_denied", "")));
  assert(backupExportUnconfirmed(new Error("transport")));
});

test("inspector and original-receipt lookups call only their authenticated private operation and exact original request", async () => {
  const calls: [string, string, unknown][] = [];
  const runtime = createInteractiveConversationRuntime(async (native, protocol, request) => {
    calls.push([native, protocol, request]);
    if (protocol === "conversation.framework.project.usage") return project;
    if (protocol === "conversation.framework.engineering.backups.list") return { backups: [backup], next_before: null };
    if (protocol === "conversation.framework.engineering.backup.export") return { request_id: id(60), status: "rejected" };
    if (protocol === "conversation.framework.mutation.receipt") return { status: "committed", ...scope };
    if (protocol === "conversation.framework.plugin.mutation.receipt") return { status: "unknown" };
    throw new Error("Unexpected invocation");
  });
  assert.equal((await runtime.inspector?.projectUsage(scope.project_id))?.totals.total_tokens, 5);
  assert.equal((await runtime.inspector?.listBackups(scope))?.backups[0]?.backup_ref, backup.backup_ref);
  assert.equal((await runtime.inspector?.exportBackup(scope, backup.backup_ref, id(60)))?.status, "rejected");
  const change = { ...scope, mutation_id: id(61), expected_revision: 1, expected_owner_epoch: 1, confirm_internal_only: true } as const;
  assert.deepEqual(await runtime.readDirectoryReceipt?.({ session: { action: "delete", request: change } }), { status: "committed", ...scope });
  const enable = { mutation_id: id(62), expected_revision: 1, plugin_id: "sample", enabled: true };
  assert.equal(await runtime.plugins?.readMutationReceipt?.({ action: "enable", request: enable }), "unknown");
  assert.deepEqual(calls, [
    ["conversation_framework_project_usage", "conversation.framework.project.usage", { project_id: scope.project_id }],
    ["conversation_framework_engineering_backups_list", "conversation.framework.engineering.backups.list", { ...scope, limit: 20 }],
    ["conversation_framework_engineering_backup_export", "conversation.framework.engineering.backup.export", { ...scope, backup_ref: backup.backup_ref, request_id: id(60) }],
    ["conversation_framework_mutation_receipt", "conversation.framework.mutation.receipt", { operation: "session.delete", request: change }],
    ["conversation_framework_plugin_mutation_receipt", "conversation.framework.plugin.mutation.receipt", { operation: "enable", request: enable }],
  ]);
  await assert.rejects(runtime.readDirectoryReceipt!({ session: { action: "delete", request: { ...change, conversation_id: id(99) } } }));
});
