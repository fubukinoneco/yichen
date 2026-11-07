import assert from "node:assert/strict";
import test from "node:test";
import { resolve } from "node:path";
import { checkPlanningFixtures, coldEnough, createPlanningFixtures, extractF23, inspectEducationUi,
  inspectProviderReadiness, observeMediaTimeline, openCoreWindows, parseArguments, realms,
  runRealEducationWork, summarizeProviders, timelineVerdict, uniqueNewExecution, uniqueVisible, nativeOutcomeUnknown } from "./current-release-core.mjs";

const inputs = ["--execute-reviewed-core", ...["program", "data", "profile", "output", "source-evidence", "package-receipt", "playwright"]
  .flatMap((key) => [`--${key}`, resolve(`fixture-${key}`)])];

test("a refused read-only readiness query does not block unrelated work or normal exit", () => {
  const rejected = { semantic: true, commandBindingValid: false };
  assert.equal(nativeOutcomeUnknown("beichen.frontend_embed_info", { force: false }, rejected), false);
  assert.equal(nativeOutcomeUnknown("llm.management.providers.snapshot", {}, rejected), false);
  assert.equal(nativeOutcomeUnknown("planning.event.create", {}, rejected), true);
  assert.equal(nativeOutcomeUnknown("beichen.frontend_embed_info", { force: false }, { semantic: false }), true);
});

test("execution requires explicit original roots, source, receipt and a bounded observation window", () => {
  assert.equal(parseArguments(inputs).observeSeconds, 0);
  assert.equal(parseArguments([...inputs, "--observe-seconds", "600"]).observeSeconds, 600);
  assert.equal(parseArguments([...inputs, "--run-real-workbench"])["run-real-workbench"], true);
  for (const extra of [["--observe-seconds", "601"], ["--observe-seconds", "NaN"], ["--execute-reviewed-core"], ["--provider", "fake"]])
    assert.throws(() => parseArguments([...inputs, ...extra]));
  assert.throws(() => parseArguments(inputs.slice(1)));
  assert.throws(() => parseArguments(inputs.filter((value) => value !== "--program")));
});

test("cold proof cannot replace unknown inventory or a live writer with absence", () => {
  const cold = { inventory_complete: true, scope_classification_complete: true, processes: [], unresolved_relevant_processes: [],
    writer_lock: { exclusive_read_open: true, bytes_read: 0 }, postmaster_pid_exists: false };
  assert.equal(coldEnough(cold), true);
  for (const changed of [{ inventory_complete: false }, { processes: [{}] }, { unresolved_relevant_processes: [{}] },
    { writer_lock: { exclusive_read_open: true, bytes_read: 1 } }, { postmaster_pid_exists: true }])
    assert.equal(coldEnough({ ...cold, ...changed }), false);
});

test("F23 projection records safe fixed tokens, never raw private log contents", () => {
  const result = extractF23("private-account secret=value\nF23 stage=archive_transaction sqlstate=42P01 SQL secret\nplanning archive failed stage=no_active_workspace SQLSTATE unavailable");
  assert.deepEqual(result, [{ code: "F23", stage: "archive_transaction", sqlstate: "42P01" },
    { code: null, stage: "no_active_workspace", sqlstate: "unavailable" }]);
  assert.ok(!JSON.stringify(result).includes("secret"));
  assert.deepEqual(extractF23("everything quiet"), []);
});

test("media verdict needs a moving real timeline and stationary paused timeline", () => {
  const samples = [{ paused: false, time: 1 }, { paused: false, time: 2.2 }, { paused: true, time: 2.3, pause_time: 2.3 }];
  assert.deepEqual(timelineVerdict(samples), { playing_time_advanced: true, paused_time_stable: true });
  assert.equal(timelineVerdict([{ ...samples[0], paused: true }, ...samples.slice(1)]).playing_time_advanced, false);
  assert.equal(timelineVerdict([samples[0], samples[1], { ...samples[2], time: 4 }]).paused_time_stable, false);
});

function sessionWith(frames) { return { browser: { contexts: () => [{ pages: () => [{ frames: () => frames }] }] } }; }
function frameWithButtons(names, clicked) {
  return { getByRole(role, { name }) {
    const found = role === "button" && names.includes(name);
    const locator = { isVisible: async () => true, click: async () => { clicked.push(name); } };
    return { count: async () => found ? 1 : 0, nth: () => locator };
  } };
}

test("UI discovery spans real pages/frames and refuses duplicate visible entries", async () => {
  const clicked = [], one = frameWithButtons(["笔记本"], clicked), two = frameWithButtons([], clicked);
  const session = sessionWith([two, one]);
  assert.equal(realms(session).length, 2);
  assert.equal((await uniqueVisible(session, "button", "笔记本")).frame, one);
  await assert.rejects(uniqueVisible(sessionWith([one, one]), "button", "笔记本"));
  await assert.rejects(uniqueVisible(session, "button", "不存在"));
});

test("window opening is a single normal click, never functional success or controller fallback", async () => {
  const clicked = [], report = {};
  await openCoreWindows(sessionWith([frameWithButtons(["模组", "笔记本", "多媒体", "研读剧场"], clicked)]), report, async () => {});
  assert.deepEqual(clicked, ["模组", "笔记本", "多媒体", "研读剧场"]);
  assert.ok(report.ui_open.every((row) => row.status === "click_completed_not_functional_acceptance"));
  const missing = {};
  await openCoreWindows(sessionWith([frameWithButtons([], [])]), missing, async () => {});
  assert.ok(missing.ui_open.every((row) => row.status === "entry_not_uniquely_visible"));
});

test("timed-out UI dispatch is retained once and never retried", async () => {
  let calls = 0;
  const frame = { getByRole: () => ({ count: async () => 1, nth: () => ({ isVisible: async () => true,
    click: async () => { calls++; throw new Error("timeout after possible dispatch"); } }) }) };
  const report = {};
  await openCoreWindows(sessionWith([frame]), report, async () => {});
  assert.equal(calls, 4);
  assert.ok(report.ui_open.every((row) => row.status === "unknown_no_replay"));
});

test("WebView observer reads native DOM media state, not a fabricated component flag", async () => {
  let index = 0, paused = false;
  const states = [{ time: 1, paused: false }, { time: 2.2, paused: false }, { time: 2.3, paused: true }, { time: 2.3, paused: true }];
  const frame = { locator(selector) { assert.equal(selector, "video, audio"); return { count: async () => 1,
    evaluate: async () => states[index++] }; } };
  const result = await observeMediaTimeline(frame, async () => { paused = true; }, async () => {});
  assert.equal(paused, true); assert.equal(index, 4);
  assert.equal(result.release, "not_yet_observed");
  assert.equal(result.verdict.playing_time_advanced, true);
  await assert.rejects(observeMediaTimeline({ locator: () => ({ count: async () => 0 }) }, async () => {}));
});

test("education missing visible App realm is not silently replaced by a Node controller", async () => {
  await assert.rejects(inspectEducationUi(sessionWith([frameWithButtons([], [])])));
});

test("real model actions require explicit approval and never replay a claimed session", async () => {
  const context = { options: {}, session: sessionWith([]), report: { workbench: { provider_snapshot_attempted: true, ready: true } } };
  await assert.rejects(runRealEducationWork(context), /Explicit real model approval/u);
  context.options["run-real-workbench"] = true;
  await assert.rejects(runRealEducationWork(context), /Expected one visible/u);
  await assert.rejects(runRealEducationWork(context), /No model submission replay/u);
  assert.equal(context.report.real_education_work.ordinary_question, "not_dispatched");
});

test("native Task observation associates only one genuinely new execution", () => {
  const before = { tasks: [{ execution_ref: "existing" }] };
  assert.equal(uniqueNewExecution(before, { tasks: [...before.tasks, { execution_ref: "created" }] }), "created");
  assert.equal(uniqueNewExecution(before, before), null);
  assert.equal(uniqueNewExecution(before, { tasks: [{ execution_ref: "one" }, { execution_ref: "two" }] }), null);
});

function providerCatalog(patch = {}, credential = { credential_present: true, credential_ref: "DO_NOT_LOG" }) {
  return { schema_version: "2.0", channels: [{ channel: { channel_id: "channel-a", provider_id: "provider-a",
    enabled: true, channel_role: "chat", auth_kind: "bearer", base_url: "DO_NOT_LOG", headers: { auth: "DO_NOT_LOG" },
    options: { secret: "DO_NOT_LOG" }, models: [{ model_id: "model-a", provider_model: "DO_NOT_LOG" }], ...patch },
  credential, routable: patch.routable ?? true }] };
}

test("provider readiness uses original nested DTO and exports only safe fields", () => {
  const summary = summarizeProviders(providerCatalog());
  assert.equal(summary.ready, true);
  assert.ok(!JSON.stringify(summary).includes("DO_NOT_LOG"));
  assert.deepEqual(summary.channels[0].model_ids, ["model-a"]);
  assert.equal(summary.status, "configuration_only_not_model_success");
  assert.equal(summarizeProviders(providerCatalog({}, { credential_present: false })).ready, false);
  assert.equal(summarizeProviders(providerCatalog({ enabled: false })).ready, false);
  assert.equal(summarizeProviders(providerCatalog({ models: [] })).ready, false);
  assert.equal(summarizeProviders(providerCatalog({ channel_role: "embedding", routable: false })).ready, false);
  assert.equal(summarizeProviders(providerCatalog({ auth_kind: "none" }, null)).ready, true);
});

test("provider snapshot is read once and NoProvider blocks only AI without configuration writes", async () => {
  let reads = 0;
  const context = { options: { "run-real-workbench": true }, session: sessionWith([]), report: { gaps: [] },
    persist: async () => {}, call: async (command, payload) => {
      reads++; assert.equal(command, "llm.management.providers.snapshot"); assert.deepEqual(payload, {});
      return { schema_version: "2.0", channels: [] };
    } };
  await inspectProviderReadiness(context); await inspectProviderReadiness(context);
  const result = await runRealEducationWork(context);
  assert.equal(reads, 1); assert.equal(context.unknown, undefined);
  assert.equal(result.ordinary_question, "blocked_NoProvider_or_readiness_unknown");
  assert.equal(result.generation, "blocked_NoProvider_or_readiness_unknown");
  assert.ok(context.report.gaps.some((gap) => gap.startsWith("NoProvider:")));
});

function planningContext({ archived = true } = {}) {
  const saved = new Map(), calls = [];
  const context = { report: { gaps: [] }, unknown: false, persist: async () => {},
    call: async (command, payload) => {
      calls.push({ command, payload: structuredClone(payload) });
      if (command === "planning.event.create") {
        const item = { item_id: `item-${saved.size}`, kind: "event", title: payload.title, notes: payload.notes,
          schedule: payload.schedule, revision: 1, archived_at_unix_ms: null, effectively_archived: false };
        saved.set(item.item_id, item);
        return { replayed: false, receipt: { mutation_id: payload.mutation_id, item: structuredClone(item), committed_at_unix_ms: 1, change_cursor: saved.size } };
      }
      if (command === "planning.item.get") return { item: structuredClone(saved.get(payload.item_id)) };
      if (command === "planning.items.list") return { items: [...saved.values(), { item_id: "unrelated", title: "PRIVATE_USER_TITLE" }], next_cursor: "more" };
      throw new Error("unexpected command");
    } };
  return { context, calls, archive() {
    if (archived) Object.assign(saved.get("item-0"), { revision: 2, archived_at_unix_ms: 2, effectively_archived: true });
  } };
}

test("planning creates exactly two unique real all-day events across calendar boundaries with receipt readback", async () => {
  const { context, calls } = planningContext();
  const result = await createPlanningFixtures(context, new Date(2026, 10, 1, 12));
  const writes = calls.filter((row) => row.command === "planning.event.create");
  assert.equal(writes.length, 2);
  assert.deepEqual(writes.map((row) => row.payload.schedule), [
    { kind: "all_day", start_date: "2026-10-28", end_date: "2026-10-29" },
    { kind: "all_day", start_date: "2026-11-02", end_date: "2026-11-03" }]);
  assert.notEqual(writes[0].payload.mutation_id, writes[1].payload.mutation_id);
  assert.ok(writes.every((row) => Object.keys(row.payload).sort().join(",") === "mutation_id,notes,schedule,title"));
  assert.equal(result.status, "created_pending_normal_maintenance");
  assert.equal(result.rows.length, 2);
  await assert.rejects(createPlanningFixtures(context), /cannot be replayed/u);
  assert.equal(calls.filter((row) => row.command === "planning.event.create").length, 2);
});

test("archive check waits only the remaining normal cycle and retains only this run's list rows", async () => {
  const fixture = planningContext(); const { context } = fixture;
  const batch = await createPlanningFixtures(context);
  let clock = batch.normal_cycle_started_at_unix_ms + 50_000;
  const waits = [];
  const result = await checkPlanningFixtures(context, { now: () => clock, wait: async (ms) => { waits.push(ms); clock += ms; fixture.archive(); } });
  assert.deepEqual(waits, [15_000]);
  assert.equal(result.status, "passed_normal_archive_and_keep_readback");
  assert.equal(result.checks.length, 1); assert.equal(result.retained, true);
  assert.ok(!JSON.stringify(result).includes("PRIVATE_USER_TITLE"));
  assert.equal(result.list_readbacks.length, 2);
});

test("busy or absent maintenance gets at most one extra normal cycle, never a forced write", async () => {
  const { context, calls } = planningContext({ archived: false });
  const batch = await createPlanningFixtures(context);
  let clock = batch.normal_cycle_started_at_unix_ms + 70_000;
  const waits = [];
  const result = await checkPlanningFixtures(context, { now: () => clock, wait: async (ms) => { waits.push(ms); clock += ms; } });
  assert.deepEqual(waits, [65_000]); assert.equal(result.checks.length, 2);
  assert.equal(result.status, "normal_archive_not_proven");
  assert.equal(calls.filter((row) => row.command === "planning.event.create").length, 2);
  assert.ok(calls.every((row) => ["planning.event.create", "planning.item.get", "planning.items.list"].includes(row.command)));
});

test("unknown creation reads the original operation exactly once and never clears unknown or creates a second event", async () => {
  const report = { commands: [] }; let writes = 0, operationReads = 0;
  const context = { report, persist: async () => {}, call: async (command) => {
    assert.equal(command, "planning.event.create"); writes++; throw new Error("unknown native transport");
  } };
  context.session = { record: report, page: { evaluate: async (_fn, { request }) => {
    assert.equal(request.command, "planning.operation.get"); operationReads++;
    const row = report.planning_fixtures.rows[0];
    assert.equal(request.payload.mutation_id, row.request.mutation_id);
    return { response: { command_id: request.command_id, outcome: { status: "succeeded", data: { receipt: {
      mutation_id: row.request.mutation_id, committed_at_unix_ms: 1, change_cursor: 1,
      item: { item_id: "original-item", kind: "event", title: row.request.title, notes: row.request.notes,
        schedule: row.request.schedule, revision: 1 } } } } } };
  } } };
  const batch = await createPlanningFixtures(context);
  assert.equal(writes, 1); assert.equal(operationReads, 1); assert.equal(context.unknown, true);
  assert.equal(batch.rows[0].outcome, "committed_receipt_recovered_original_unknown_retained");
  assert.equal(batch.status, "partial_unknown_no_more_writes");
  await checkPlanningFixtures(context); assert.equal(operationReads, 1);
});
