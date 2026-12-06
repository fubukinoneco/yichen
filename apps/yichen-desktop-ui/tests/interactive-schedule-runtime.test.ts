import assert from "node:assert/strict";
import test from "node:test";
import {
  createInteractiveScheduleRuntime,
  interactiveScheduleRuntime,
  SCHEDULE_CAPACITY_WARNING,
  type MutationResult,
  type ScheduleDefinition,
  type ScheduleRecord,
  type ScheduleTiming,
} from "../src/platform/interactive-schedule-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const SID = "a".repeat(32);
const OTHER = "b".repeat(32);
const OP = "c".repeat(32);
const UNCONFIRMED = "conversation.framework.schedule_response_unconfirmed";
const MAX_UNIX_MS = 253402300799999;
const once: ScheduleTiming = { kind: "once", at_unix_ms: 1000 };
function definition(timing: ScheduleTiming = once): ScheduleDefinition {
  return { title: "Schedule", prompt: "Prompt", target: { kind: "new_conversation", project_id: null },
    model_option_ref: null, timing, missed_policy: "skip", enabled: true };
}
function record(scheduleId = SID, timing: ScheduleTiming = once): ScheduleRecord {
  return { schedule_id: scheduleId, owner: { subject_id: "native-subject", workspace_id: "native-workspace" },
    revision: 1, definition: definition(timing), next_due_unix_ms: 1000, created_at_unix_ms: 10, updated_at_unix_ms: 20 };
}
function receipt(overrides: Partial<MutationResult> = {}): MutationResult {
  return { schedule_id: SID, revision: 1, changed: true, removed: false, next_due_unix_ms: 1000, ...overrides };
}
async function unconfirmed(action: () => Promise<unknown>): Promise<void> {
  await assert.rejects(action, (error: unknown) => {
    assert.ok(error instanceof DesktopRuntimeError);
    assert.deepEqual(error, new DesktopRuntimeError(UNCONFIRMED, ""));
    return true;
  });
}

test("all six methods use exact routes and payloads without renderer authority", async () => {
  const calls: Array<{ name: string; operation: string; payload: unknown }> = [];
  const item = record();
  const runtime = createInteractiveScheduleRuntime(async (name, operation, payload) => {
    calls.push({ name, operation, payload: structuredClone(payload) });
    switch (operation) {
      case "conversation.framework.schedule.list": return { schedules: [item] };
      case "conversation.framework.schedule.get": return { schedule: item };
      case "conversation.framework.schedule.create": return { result: receipt() };
      case "conversation.framework.schedule.update": return { result: receipt({ revision: 2 }) };
      case "conversation.framework.schedule.set_enabled": return { result: receipt({ revision: 2, changed: false }) };
      case "conversation.framework.schedule.remove": return { result: receipt({ revision: 3, removed: true, next_due_unix_ms: null }) };
      default: throw new Error("Unexpected route");
    }
  });
  const authority = { owner: { subject_id: "forged", workspace_id: "forged" }, owner_person_id: "forged",
    subject_id: "forged", workspace_id: "forged", identity_epoch: "forged" };
  const draft = definition();
  const listed = await runtime.list();
  assert.deepEqual(listed, [item]);
  assert.deepEqual(listed[0]?.owner, item.owner);
  assert.deepEqual(await runtime.get(SID), item);
  await runtime.create({ ...authority, operation_id: OP, definition: draft });
  await runtime.update({ ...authority, operation_id: "d".repeat(32), schedule_id: SID, expected_revision: 1, definition: draft });
  await runtime.setEnabled({ ...authority, operation_id: "e".repeat(32), schedule_id: SID, expected_revision: 2, enabled: false });
  await runtime.remove({ ...authority, operation_id: "f".repeat(32), schedule_id: SID, expected_revision: 2 });
  assert.deepEqual(calls, [
    { name: "conversation_framework_schedule_list", operation: "conversation.framework.schedule.list", payload: {} },
    { name: "conversation_framework_schedule_get", operation: "conversation.framework.schedule.get", payload: { schedule_id: SID } },
    { name: "conversation_framework_schedule_create", operation: "conversation.framework.schedule.create", payload: { operation_id: OP, definition: draft } },
    { name: "conversation_framework_schedule_update", operation: "conversation.framework.schedule.update", payload: { operation_id: "d".repeat(32), schedule_id: SID, expected_revision: 1, definition: draft } },
    { name: "conversation_framework_schedule_set_enabled", operation: "conversation.framework.schedule.set_enabled", payload: { operation_id: "e".repeat(32), schedule_id: SID, expected_revision: 2, enabled: false } },
    { name: "conversation_framework_schedule_remove", operation: "conversation.framework.schedule.remove", payload: { operation_id: "f".repeat(32), schedule_id: SID, expected_revision: 2 } },
  ]);
  for (const method of ["list", "get", "create", "update", "setEnabled", "remove"] as const) {
    assert.equal(typeof interactiveScheduleRuntime[method], "function");
  }
});

test("schedule directory keeps editable records with only the exact storage warning", async () => {
  const row = record();
  const runtime = createInteractiveScheduleRuntime(async () => ({ schedules: [row], warning_code: SCHEDULE_CAPACITY_WARNING }));
  assert.deepEqual(await runtime.directory?.(), { schedules: [row], warning: SCHEDULE_CAPACITY_WARNING });
  assert.deepEqual(await runtime.list(), [row]);
  const unsafe = createInteractiveScheduleRuntime(async () => ({ schedules: [row], warning_code: "archive path info" }));
  await unconfirmed(unsafe.list);
});

test("latest occurrence preserves only bounded receipt fields and is separate from the next cursor", async () => {
  const occurrence = { occurrence_id: OP, schedule_revision: 1, due_unix_ms: 1000, updated_at_unix_ms: 1100,
    outcome: "completed" as const, receipt: { project_id: SID, conversation_id: OTHER, turn_id: OP } };
  const row: ScheduleRecord = { ...record(), next_due_unix_ms: null, state: "no_next_run", latest_occurrence: occurrence };
  const runtime = createInteractiveScheduleRuntime(async (_name, operation) =>
    operation === "conversation.framework.schedule.list" ? { schedules: [row] } : { schedule: row });
  const fetched = await runtime.get(SID);
  assert.deepEqual(fetched, row);
  assert.deepEqual(await runtime.list(), [row]);
  assert.notStrictEqual(fetched.latest_occurrence, occurrence);
  assert.notStrictEqual(fetched.latest_occurrence?.receipt, occurrence.receipt);
  const empty = { ...row, state: "paused", latest_occurrence: null };
  assert.deepEqual(await createInteractiveScheduleRuntime(async () => ({ schedule: empty })).get(SID), empty);
  for (const invalid of [
    { ...row, state: "completed" },
    { ...row, latest_occurrence: { ...occurrence, schedule_revision: 2 } },
    { ...row, latest_occurrence: { ...occurrence, outcome: "running" } },
    { ...row, latest_occurrence: { ...occurrence, updated_at_unix_ms: 999 } },
    { ...row, latest_occurrence: { ...occurrence, receipt: { turn_id: "unbound" } } },
    { ...row, latest_occurrence: { ...occurrence, receipt: { ...occurrence.receipt, prompt: "private" } } },
  ]) {
    await unconfirmed(() => createInteractiveScheduleRuntime(async () => ({ schedule: invalid })).get(SID));
  }
});

test("all timing forms and both target kinds are accepted without computing due times", async () => {
  const timings: readonly ScheduleTiming[] = [
    { kind: "once", at_unix_ms: 0 },
    { kind: "interval", start_unix_ms: MAX_UNIX_MS, interval_seconds: 60 },
    { kind: "calendar", frequency: "daily", timezone: "UTC", local_time: "00:00" },
    { kind: "calendar", frequency: "weekly", timezone: "Asia/Shanghai", local_time: "23:59", weekdays: [0, 2, 6] },
    { kind: "calendar", frequency: "monthly", timezone: "America/New_York", local_time: "02:30", day: 31 },
    { kind: "calendar", frequency: "yearly", timezone: "Europe/London", local_time: "01:30", month: 2, day: 29 },
  ];
  for (const timing of timings) {
    const item = record(SID, timing);
    const runtime = createInteractiveScheduleRuntime(async (_name, operation, payload) => {
      if (operation === "conversation.framework.schedule.create") {
        assert.deepEqual(payload, { operation_id: OP, definition: definition(timing) });
        return { result: receipt({ next_due_unix_ms: null }) };
      }
      if (operation === "conversation.framework.schedule.get") return { schedule: item };
      return { schedules: [item] };
    });
    assert.equal((await runtime.create({ operation_id: OP, definition: definition(timing) })).next_due_unix_ms, null);
    assert.deepEqual((await runtime.get(SID)).definition.timing, timing);
    assert.deepEqual((await runtime.list())[0]?.definition.timing, timing);
  }
  const existing = { ...record(), definition: { ...definition(), target: {
    kind: "existing_conversation" as const, project_id: SID, conversation_id: OTHER,
  }, model_option_ref: "native-option", missed_policy: "latest" as const, enabled: false } };
  const runtime = createInteractiveScheduleRuntime(async () => ({ schedule: existing }));
  assert.deepEqual(await runtime.get(SID), existing);
});

test("requests preserve provided-model default omissions and reject nested authority", async () => {
  const draft = { title: "Schedule", prompt: "Prompt", target: { kind: "new_conversation" as const }, timing: once };
  let calls = 0;
  const runtime = createInteractiveScheduleRuntime(async (_name, _operation, payload) => {
    calls += 1;
    assert.deepEqual(payload, { operation_id: OP, definition: draft });
    return { result: receipt() };
  });
  await runtime.create({ operation_id: OP, definition: draft });
  const injected = { ...draft, owner: { subject_id: "forged", workspace_id: "forged" } };
  await assert.rejects(() => runtime.create({ operation_id: OP, definition: injected }), (error: unknown) => {
    assert.deepEqual(error, new DesktopRuntimeError("conversation.framework.schedule_request_invalid", ""));
    return true;
  });
  assert.equal(calls, 1);
});

test("records, owners, definitions, targets, timing and selector arrays are detached", async () => {
  const wire = record(SID, { kind: "calendar", frequency: "weekly", timezone: "UTC", local_time: "12:00", weekdays: [1, 4] });
  const runtime = createInteractiveScheduleRuntime(async (_name, operation) =>
    operation === "conversation.framework.schedule.list" ? { schedules: [wire] } : { schedule: wire });
  const first = await runtime.get(SID);
  const listed = await runtime.list();
  assert.notStrictEqual(first, wire);
  assert.notStrictEqual(listed[0], wire);
  assert.notStrictEqual(listed[0], first);
  assert.notStrictEqual(first.owner, wire.owner);
  assert.notStrictEqual(first.definition, wire.definition);
  assert.notStrictEqual(first.definition.target, wire.definition.target);
  assert.notStrictEqual(first.definition.timing, wire.definition.timing);
  const before = structuredClone(first);
  if (first.definition.timing.kind === "calendar" && first.definition.timing.frequency === "weekly" &&
      wire.definition.timing.kind === "calendar" && wire.definition.timing.frequency === "weekly") {
    assert.notStrictEqual(first.definition.timing.weekdays, wire.definition.timing.weekdays);
    (wire.definition.timing.weekdays as number[]).push(6);
  } else assert.fail("Expected weekly fixtures");
  (wire.owner as { subject_id: string }).subject_id = "changed-native-subject";
  assert.deepEqual(first, before);
  assert.deepEqual(listed[0], before);
});

test("mutation validation binds to the submitted snapshot, not a caller-mutated request", async () => {
  let finish: (value: unknown) => void = () => assert.fail("Request not started");
  let captured: unknown;
  const waiting = new Promise<unknown>((resolve) => { finish = resolve; });
  const runtime = createInteractiveScheduleRuntime(async (_name, _operation, payload) => {
    captured = payload;
    return waiting;
  });
  const draft = definition({ kind: "calendar", frequency: "weekly", timezone: "UTC", local_time: "12:00", weekdays: [1] });
  const request = { operation_id: OP, schedule_id: SID, expected_revision: 1, definition: draft };
  const pending = runtime.update(request);
  request.schedule_id = OTHER;
  request.expected_revision = 99;
  if (draft.timing.kind === "calendar" && draft.timing.frequency === "weekly") (draft.timing.weekdays as number[]).push(5);
  assert.deepEqual(captured, { operation_id: OP, schedule_id: SID, expected_revision: 1,
    definition: definition({ kind: "calendar", frequency: "weekly", timezone: "UTC", local_time: "12:00", weekdays: [1] }) });
  finish({ result: receipt({ revision: 2 }) });
  assert.equal((await pending).schedule_id, SID);
});

test("list enforces its bound, strict ID order, uniqueness and response shape", async () => {
  const full = Array.from({ length: 128 }, (_value, index) => record(index.toString(16).padStart(32, "0")));
  const accepted = createInteractiveScheduleRuntime(async () => ({ schedules: full }));
  assert.equal((await accepted.list()).length, 128);
  const empty = createInteractiveScheduleRuntime(async () => ({ schedules: [] }));
  assert.deepEqual(await empty.list(), []);
  const malformed: unknown[] = [
    {}, null, [], { schedules: null }, { schedules: {} },
    { schedules: [], owner: {} },
    { schedules: [record(), record()] },
    { schedules: [record(OTHER), record(SID)] },
    { schedules: [...full, record("f".repeat(32))] },
  ];
  for (const value of malformed) {
    const runtime = createInteractiveScheduleRuntime(async () => value);
    await unconfirmed(() => runtime.list());
  }
});

test("get rejects a mismatched ID and malformed record fields", async () => {
  const good = record();
  const malformed: unknown[] = [
    { ...good, schedule_id: OTHER },
    { ...good, schedule_id: "A".repeat(32) },
    { ...good, revision: 0 }, { ...good, revision: true }, { ...good, revision: 1.5 },
    { ...good, revision: Number.MAX_SAFE_INTEGER + 1 },
    { ...good, owner: { subject_id: "has space", workspace_id: "workspace" } },
    { ...good, owner: { subject_id: "subject", workspace_id: "\u0085" } },
    { ...good, owner: { ...good.owner, owner_person_id: "extra" } },
    { ...good, updated_at_unix_ms: 9 },
    { ...good, definition: { ...good.definition, enabled: "true" } },
    { ...good, definition: { ...good.definition, missed_policy: "all" } },
    { ...good, definition: { ...good.definition, title: "\u001c" } },
    { ...good, definition: { ...good.definition, title: "x".repeat(129) } },
    { ...good, definition: { ...good.definition, prompt: "\ud800" } },
    { ...good, definition: { ...good.definition, prompt: "a\0b" } },
    { ...good, definition: { ...good.definition, prompt: "x".repeat(24577) } },
    { ...good, definition: { ...good.definition, model_option_ref: "" } },
    { ...good, definition: { ...good.definition, model_option_ref: "x".repeat(257) } },
    { ...good, definition: { ...good.definition, target: { kind: "new_conversation" } } },
    { ...good, definition: { ...good.definition, target: { kind: "existing_conversation", project_id: SID, conversation_id: false } } },
    { ...good, owner_person_id: "extra" },
    Object.fromEntries(Object.entries(good).filter(([key]) => key !== "revision")),
  ];
  for (const value of [-1, 0.5, MAX_UNIX_MS + 1, true, "1000", NaN, Infinity]) {
    for (const field of ["next_due_unix_ms", "created_at_unix_ms", "updated_at_unix_ms"]) malformed.push({ ...good, [field]: value });
  }
  malformed.push({ ...good, created_at_unix_ms: null }, { ...good, updated_at_unix_ms: null });
  for (const value of malformed) {
    const runtime = createInteractiveScheduleRuntime(async () => ({ schedule: value }));
    await unconfirmed(() => runtime.get(SID));
  }
  for (const value of [{}, { schedule: null }, { schedule: good, result: {} }]) {
    const runtime = createInteractiveScheduleRuntime(async () => value);
    await unconfirmed(() => runtime.get(SID));
  }
  const limits = { ...good, next_due_unix_ms: null, created_at_unix_ms: 0, updated_at_unix_ms: MAX_UNIX_MS };
  assert.deepEqual(await createInteractiveScheduleRuntime(async () => ({ schedule: limits })).get(SID), limits);
});

test("invalid timing values and unused selectors are rejected", async () => {
  const calendar = { kind: "calendar", timezone: "UTC", local_time: "12:00" };
  const malformed: unknown[] = [
    { kind: "once", at_unix_ms: true }, { kind: "once", at_unix_ms: -1 },
    { kind: "once", at_unix_ms: 1.5 }, { kind: "once", at_unix_ms: "1000" },
    { kind: "once", at_unix_ms: 1000, timezone: null },
    { kind: "interval", start_unix_ms: 0, interval_seconds: 59 },
    { kind: "interval", start_unix_ms: 0, interval_seconds: true },
    { kind: "interval", start_unix_ms: false, interval_seconds: 60 },
    { ...calendar, frequency: "daily", timezone: "" },
    { ...calendar, frequency: "daily", timezone: null },
    { ...calendar, frequency: "daily", local_time: "24:00" },
    { ...calendar, frequency: "daily", local_time: "12:60" },
    { ...calendar, frequency: "daily", day: null },
    { ...calendar, frequency: "weekly", weekdays: [] },
    { ...calendar, frequency: "weekly", weekdays: [1, 1] },
    { ...calendar, frequency: "weekly", weekdays: [7] },
    { ...calendar, frequency: "weekly", weekdays: [true] },
    { ...calendar, frequency: "weekly", weekdays: [0.5] },
    { ...calendar, frequency: "monthly", day: 0 },
    { ...calendar, frequency: "monthly", day: 32 },
    { ...calendar, frequency: "yearly", month: 2, day: 30 },
    { ...calendar, frequency: "yearly", month: 4, day: 31 },
    { ...calendar, frequency: "yearly", month: 13, day: 1 },
    { ...calendar, frequency: "unknown" },
  ];
  for (const timing of malformed) {
    const item = { ...record(), definition: { ...definition(), timing } };
    const runtime = createInteractiveScheduleRuntime(async () => ({ schedule: item }));
    await unconfirmed(() => runtime.get(SID));
  }
});

test("changed and no-op mutations enforce the original expected revision", async () => {
  for (const changed of [false, true]) {
    const expected = 4;
    const original = receipt({ revision: expected + (changed ? 1 : 0), changed });
    const runtime = createInteractiveScheduleRuntime(async () => ({ result: original }));
    const request = { operation_id: OP, schedule_id: SID, expected_revision: expected };
    const updated = await runtime.update({ ...request, definition: definition() });
    const enabled = await runtime.setEnabled({ ...request, enabled: false });
    assert.deepEqual(updated, original);
    assert.deepEqual(enabled, original);
    assert.notStrictEqual(updated, original);
    assert.notStrictEqual(enabled, original);
    const wrong = createInteractiveScheduleRuntime(async () => ({ result: { ...original, revision: expected + (changed ? 0 : 1) } }));
    await unconfirmed(() => wrong.update({ ...request, definition: definition() }));
    await unconfirmed(() => wrong.setEnabled({ ...request, enabled: false }));
  }
});

test("mutation receipts reject bad IDs, times, booleans, revisions and shapes", async () => {
  const good = receipt({ revision: 5 });
  const malformed: unknown[] = [
    null, {}, { ...good, schedule_id: OTHER }, { ...good, schedule_id: "../schedule" },
    { ...good, changed: 1 }, { ...good, removed: "false" }, { ...good, removed: true },
    { ...good, revision: "5" }, { ...good, revision: true }, { ...good, revision: 0 },
    { ...good, revision: 4.5 }, { ...good, revision: 6 },
    { ...good, next_due_unix_ms: true }, { ...good, next_due_unix_ms: -1 },
    { ...good, next_due_unix_ms: MAX_UNIX_MS + 1 }, { ...good, next_due_unix_ms: 1.5 },
    { ...good, next_due_unix_ms: "1000" }, { ...good, operation_id: OP },
    Object.fromEntries(Object.entries(good).filter(([key]) => key !== "removed")),
  ];
  for (const value of malformed) {
    const runtime = createInteractiveScheduleRuntime(async () => ({ result: value }));
    await unconfirmed(() => runtime.update({ operation_id: OP, schedule_id: SID, expected_revision: 4, definition: definition() }));
  }
  for (const value of [{}, { result: good, schedule: record() }, { result: null }]) {
    const runtime = createInteractiveScheduleRuntime(async () => value);
    await unconfirmed(() => runtime.setEnabled({ operation_id: OP, schedule_id: SID, expected_revision: 4, enabled: true }));
  }
});

test("create requires revision one, changed true and removed false", async () => {
  for (const value of [receipt({ revision: 2 }), receipt({ changed: false }), receipt({ removed: true }), receipt({ schedule_id: "bad" })]) {
    const runtime = createInteractiveScheduleRuntime(async () => ({ result: value }));
    await unconfirmed(() => runtime.create({ operation_id: OP, definition: definition() }));
  }
  const original = receipt({ schedule_id: OTHER });
  const runtime = createInteractiveScheduleRuntime(async () => ({ result: original }));
  assert.deepEqual(await runtime.create({ operation_id: OP, definition: definition() }), original);
});

test("remove requires changed true, removed true, revision increment and null due", async () => {
  const valid = receipt({ revision: 5, removed: true, next_due_unix_ms: null });
  const request = { operation_id: OP, schedule_id: SID, expected_revision: 4 };
  assert.deepEqual(await createInteractiveScheduleRuntime(async () => ({ result: valid })).remove(request), valid);
  for (const value of [
    { ...valid, changed: false }, { ...valid, changed: false, revision: 4 },
    { ...valid, removed: false }, { ...valid, revision: 4 },
    { ...valid, next_due_unix_ms: 0 }, { ...valid, schedule_id: OTHER },
  ]) {
    await unconfirmed(() => createInteractiveScheduleRuntime(async () => ({ result: value })).remove(request));
  }
});

test("replays retain the original result and operation ID without new-execution inference", async () => {
  const calls: unknown[] = [];
  const original = receipt({ revision: 7, removed: true, next_due_unix_ms: null });
  const runtime = createInteractiveScheduleRuntime(async (_name, _operation, payload) => {
    calls.push(structuredClone(payload));
    return { result: original };
  });
  const request = { operation_id: OP, schedule_id: SID, expected_revision: 6 };
  const first = await runtime.remove(request);
  const replay = await runtime.remove(request);
  assert.deepEqual(first, original);
  assert.deepEqual(replay, original);
  assert.notStrictEqual(first, replay);
  assert.equal(calls.length, 2);
  assert.deepEqual(calls, [request, request]);
});

test("invoke failures propagate unchanged, never become empty lists and are not retried", async () => {
  for (const failure of [
    new DesktopRuntimeError("conversation.framework.schedule_revision_conflict", "trace"),
    new DesktopRuntimeError("conversation.framework.storage_result_unknown", "trace"),
    new Error("Transport unavailable"),
  ]) {
    let calls = 0;
    const runtime = createInteractiveScheduleRuntime(async () => { calls += 1; throw failure; });
    await assert.rejects(() => runtime.list(), (error: unknown) => error === failure);
    assert.equal(calls, 1);
    await assert.rejects(() => runtime.update({ operation_id: OP, schedule_id: SID, expected_revision: 1, definition: definition() }),
      (error: unknown) => error === failure);
    assert.equal(calls, 2);
  }
});
