import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import * as native from "./native-session.mjs";
import { childEnvironment, ordinaryPath } from "./mainline-two-client.mjs";
import { inspectU104GuestSource } from "./mainline-existing-host-two-client.mjs";

const workspace = resolve("I:/yichen");
const same = (a, b) => native.pathKey(a) === native.pathKey(b);
const commands = new Map([
  ["identity.auth_status", "identity_auth_status"], ["identity.login", "identity_login"],
  ["desktop.version_maintenance", "desktop_version_maintenance"],
  ["notebook.inspect", "notebook_native_command"], ["notebook.list", "notebook_native_command"],
  ["notebook.get", "notebook_native_command"], ["notebook.operation_get", "notebook_native_command"],
  ["component.catalog", "component_catalog"], ["component.instance_list", "component_instance_list"],
  ["beichen.frontend_embed_info", "beichen_frontend_embed_info"],
  ["llm.task.list", "llm_workbench_task_list"], ["llm.task.get", "llm_workbench_task_get"],
  ["llm.management.providers.snapshot", "llm_workbench_provider_management_snapshot"],
  ["planning.inspect", "planning_inspect"], ["planning.event.create", "planning_event_create"],
  ["planning.item.get", "planning_item_get"], ["planning.items.list", "planning_items_list"],
  ["planning.operation.get", "planning_operation_get"],
]);
const json = async (path, maximum = 16 * 1024 * 1024) => {
  assert.ok((await ordinaryPath(path, "file")).size <= maximum, "Bounded source file required");
  return JSON.parse((await readFile(path, "utf8")).replace(/^\uFEFF/u, ""));
};
const failure = (error) => ({ code: error?.semantic ? "native_semantic_failure" : "observation_failed",
  semantic: error?.semantic === true, command_binding_valid: error?.commandBindingValid === true });

export function nativeOutcomeUnknown(command, payload, error) {
  if (error.semantic && error.commandBindingValid) return false;
  const readinessRead = command === "llm.management.providers.snapshot"
    || command === "beichen.frontend_embed_info" && payload.force === false;
  return !(readinessRead && error.semantic);
}

export function parseArguments(args) {
  const values = {};
  const required = ["program", "data", "profile", "output", "source-evidence", "package-receipt", "playwright"];
  for (let i = 0; i < args.length; i++) {
    const key = args[i].replace(/^--/, "");
    assert.ok(required.includes(key) || ["execute-reviewed-core", "run-real-workbench", "observe-seconds"].includes(key), "Unknown argument");
    assert.ok(!(key in values), "Duplicate argument");
    if (["execute-reviewed-core", "run-real-workbench"].includes(key)) values[key] = true;
    else { const value = args[++i]; assert.ok(value && !value.startsWith("--"), "Argument value required"); values[key] = value; }
  }
  assert.equal(values["execute-reviewed-core"], true, "Explicit execution approval switch required");
  for (const key of required) assert.ok(typeof values[key] === "string" && isAbsolute(values[key]), `Absolute ${key} required`);
  const observeSeconds = Number(values["observe-seconds"] ?? 0);
  assert.ok(Number.isInteger(observeSeconds) && observeSeconds >= 0 && observeSeconds <= 600, "Bounded UI observation required");
  return { ...values, observeSeconds };
}

export function coldEnough(value) {
  return value?.inventory_complete === true && value.scope_classification_complete === true
    && value.processes?.length === 0 && value.unresolved_relevant_processes?.length === 0
    && value.writer_lock?.exclusive_read_open === true && value.writer_lock.bytes_read === 0
    && value.postmaster_pid_exists === false;
}

// Only fixed diagnostic tokens are retained; raw log lines may contain private data.
export function extractF23(text) {
  return text.split(/\r?\n/u).filter((line) => /F23|planning.*archive|archive.*planning/iu.test(line)).map((line) => ({
    code: /F23/u.test(line) ? "F23" : null,
    stage: /(?:stage[=: ]+)([a-z_]{1,64})/u.exec(line)?.[1] ?? null,
    sqlstate: /(?:sqlstate|SQLSTATE)[=: ]+([A-Z0-9]{5}|unavailable)\b/u.exec(line)?.[1] ?? null,
  })).slice(0, 100);
}

export function timelineVerdict(samples) {
  assert.equal(samples.length, 3);
  const [a, b, c] = samples;
  return { playing_time_advanced: a.paused === false && b.paused === false && b.time > a.time + 0.1,
    paused_time_stable: b.paused === false && c.paused === true && Math.abs(c.time - c.pause_time) <= 0.1 };
}

export function realms(session) {
  return session.browser.contexts().flatMap((context) => context.pages()).flatMap((page) => page.frames());
}

// Inspect DOM, never a framework controller, React state, or private runtime globals.
export async function snapshotRealms(session, output, label) {
  const observations = [];
  for (const [index, frame] of realms(session).entries()) {
    try {
      observations.push({ index, origin: new URL(frame.url()).origin, dom: await frame.locator("body").ariaSnapshot({ timeout: 5000 }) });
    } catch { observations.push({ index, status: "realm_not_observable" }); }
  }
  await writeFile(resolve(output, `${label}.realms.json`), JSON.stringify(observations, null, 2));
  for (const [index, page] of session.browser.contexts().flatMap((context) => context.pages()).entries()) {
    try { await page.screenshot({ path: resolve(output, `${label}.page-${index}.png`), timeout: 10_000 }); } catch { /* Closed realm remains recorded above. */ }
  }
  return observations.map(({ dom, ...row }) => row);
}

export async function uniqueVisible(session, role, name) {
  const matches = [];
  for (const frame of realms(session)) {
    const locator = frame.getByRole(role, { name, exact: true });
    for (let i = 0; i < await locator.count(); i++) if (await locator.nth(i).isVisible()) matches.push({ frame, locator: locator.nth(i) });
  }
  assert.equal(matches.length, 1, `Expected one visible ${role}: ${name}`);
  return matches[0];
}

export async function openCoreWindows(session, report, persist) {
  // Labels are original desktop catalog names; ambiguity requires live UI inspection.
  for (const name of ["模组", "笔记本", "多媒体"]) {
    const row = { name, status: "not_opened" }; (report.ui_open ??= []).push(row);
    try {
      const { locator } = await uniqueVisible(session, "button", name);
      row.selector = { role: "button", name, exact: true };
      row.status = "dispatching_once"; await persist();
      await locator.click({ timeout: 10_000 });
      row.status = "click_completed_not_functional_acceptance";
    } catch { row.status = row.status === "dispatching_once" ? "unknown_no_replay" : "entry_not_uniquely_visible"; }
    await persist();
  }
  const education = { name: "研读剧场", status: "entry_not_uniquely_visible" }; report.ui_open.push(education);
  try {
    const { locator } = await uniqueVisible(session, "button", education.name);
    education.status = "dispatching_once"; await persist();
    await locator.click({ timeout: 10_000 }); education.status = "click_completed_not_functional_acceptance";
  } catch { if (education.status === "dispatching_once") education.status = "unknown_no_replay"; }
  await persist();
}

export async function inspectEducationUi(session) {
  const { frame } = await uniqueVisible(session, "navigation", "研究阅读视图");
  const sidebar = frame.getByRole("complementary", { name: "随读问答", exact: true });
  assert.equal(await sidebar.count(), 1); assert.ok(await sidebar.isVisible());
  const draft = sidebar.getByRole("textbox", { name: "随读问题", exact: true });
  await draft.fill("当前页面的主要内容是什么？");
  assert.ok(await sidebar.getByRole("button", { name: "发送", exact: true }).isEnabled());
  await draft.fill("");
  await frame.getByRole("button", { name: "课堂课件", exact: true }).click({ timeout: 10_000 });
  assert.ok(await frame.getByRole("button", { name: "导出 PPTX", exact: true }).isVisible());
  await frame.getByRole("button", { name: "阅读总览", exact: true }).click({ timeout: 10_000 });
  return { status: "passed_ui_entry_only", ordinary_chat_draft: true, courseware_export_button_visible: true,
    generation: "not_dispatched_in_entry_check", pptx_save: "not_executed_os_picker_required",
    source_preparation: "not_executed_os_picker_required", package_save: "not_executed_os_picker_required" };
}

export function summarizeProviders(snapshot) {
  assert.equal(snapshot.schema_version, "2.0"); assert.ok(Array.isArray(snapshot.channels));
  const channels = snapshot.channels.map(({ channel, credential, routable }) => {
    assert.ok(typeof channel?.channel_id === "string" && typeof channel.provider_id === "string"
      && typeof channel.enabled === "boolean" && typeof routable === "boolean" && Array.isArray(channel.models)
      && ["none", "bearer"].includes(channel.auth_kind), "Original provider catalog DTO required");
    assert.ok(channel.models.every((model) => typeof model.model_id === "string" && model.model_id.length > 0));
    return { channel_id: channel.channel_id, provider_id: channel.provider_id, enabled: channel.enabled,
      routable, channel_role: channel.channel_role, model_ids: channel.models.map((model) => model.model_id),
      auth_kind: channel.auth_kind, credential_present: credential?.credential_present === true };
  });
  return { channels, ready: channels.some((row) => row.enabled && row.routable && row.channel_role === "chat"
    && row.model_ids.length > 0 && (row.auth_kind === "none" || row.credential_present)),
  status: "configuration_only_not_model_success" };
}

export async function inspectProviderReadiness(context) {
  if (context.report.workbench?.provider_snapshot_attempted) return context.report.workbench;
  context.report.workbench = { provider_snapshot_attempted: true, ready: false, status: "snapshot_pending" };
  await context.persist();
  try {
    // Never attach the full catalog to report: base URL, options and credential refs are excluded.
    Object.assign(context.report.workbench, summarizeProviders(await context.call("llm.management.providers.snapshot", {})));
    if (!context.report.workbench.ready) (context.report.gaps ??= []).push("NoProvider: current Workbench source has no enabled routable chat model with required credential; AI segment blocked.");
  } catch (error) {
    context.report.workbench.status = "snapshot_failed_AI_blocked";
    context.report.workbench.failure = failure(error);
    (context.report.gaps ??= []).push("Workbench provider readiness unknown; AI segment blocked, no provider configuration changed.");
  }
  await context.persist(); return context.report.workbench;
}

function calendarDate(now, offset) {
  const date = new Date(now); assert.ok(Number.isFinite(date.getTime()));
  date.setDate(date.getDate() + offset);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

function ownPlanningItem(row, item) {
  assert.equal(item.item_id, row.receipt.item.item_id); assert.equal(item.kind, "event");
  assert.equal(item.title, row.request.title); assert.equal(item.notes, row.request.notes);
  assert.deepEqual(item.schedule, row.request.schedule);
  assert.ok(Number.isSafeInteger(item.revision) && item.revision >= row.receipt.item.revision);
  return item;
}

export async function createPlanningFixtures(context, now = new Date()) {
  assert.ok(!context.report.planning_fixtures, "Planning fixture creation cannot be replayed");
  const runid = randomBytes(12).toString("hex");
  const batch = context.report.planning_fixtures = { runid, status: "creating", rows: [], retained: true,
    created_at_unix_ms: Date.now(), normal_cycle_minimum_ms: 65_000 };
  await context.persist();
  for (const [label, start, end] of [["OLD", -4, -3], ["KEEP", 1, 2]]) {
    if (context.unknown) { batch.status = "partial_unknown_no_more_writes"; break; }
    const row = { label, outcome: "intent", request: { mutation_id: `core_${runid}_archive_${label.toLowerCase()}`,
      title: `CORE_F23_${runid}_${label}`, notes: "Owned acceptance fixture; no reminders; retain for readback.",
      schedule: { kind: "all_day", start_date: calendarDate(now, start), end_date: calendarDate(now, end) } } };
    batch.rows.push(row); await context.persist();
    try {
      row.outcome = "submitted_once"; await context.persist();
      const result = await context.call("planning.event.create", row.request);
      row.receipt = result.receipt; row.replayed = result.replayed;
      assert.equal(row.replayed, false, "Fresh mutation must not reuse an older operation");
      row.outcome = "committed";
    } catch (error) {
      row.failure = failure(error);
      row.outcome = error.semantic && error.commandBindingValid ? "failed" : "unknown";
      if (row.outcome === "unknown") {
        context.unknown = true;
        // One original receipt read is allowed even when the generic call gate is closed.
        row.original_operation_get_attempted = true; await context.persist();
        try {
          const read = context.unknown
            ? await native.invoke(context.session, "planning_operation_get", "planning.operation.get", { mutation_id: row.request.mutation_id })
            : await context.call("planning.operation.get", { mutation_id: row.request.mutation_id });
          if (read.receipt) { row.receipt = read.receipt; row.outcome = "committed_receipt_recovered_original_unknown_retained"; }
        } catch (readError) { row.operation_read_failure = failure(readError); }
      }
    }
    if (row.receipt) {
      try {
        assert.equal(row.receipt.mutation_id, row.request.mutation_id);
        assert.ok(Number.isSafeInteger(row.receipt.committed_at_unix_ms) && row.receipt.committed_at_unix_ms > 0);
        assert.ok(Number.isSafeInteger(row.receipt.change_cursor) && row.receipt.change_cursor > 0);
        ownPlanningItem(row, row.receipt.item);
        if (!context.unknown) row.initial_readback = ownPlanningItem(row,
          (await context.call("planning.item.get", { item_id: row.receipt.item.item_id })).item);
      } catch (error) { row.validation_failure = failure(error); }
    }
    await context.persist();
  }
  batch.normal_cycle_started_at_unix_ms = Date.now();
  if (batch.rows.length === 2 && batch.rows.every((row) => row.outcome === "committed" && row.initial_readback && !row.validation_failure))
    batch.status = "created_pending_normal_maintenance";
  else if (batch.status === "creating") batch.status = "failed_or_unknown_no_replay";
  await context.persist(); return batch;
}

export async function checkPlanningFixtures(context, { now = Date.now, wait = native.delay } = {}) {
  const batch = context.report.planning_fixtures;
  if (!batch || batch.status !== "created_pending_normal_maintenance" || context.unknown) return batch;
  assert.ok(!batch.check_attempted, "Bounded planning check cannot be restarted"); batch.check_attempted = true;
  const remaining = batch.normal_cycle_minimum_ms - (now() - batch.normal_cycle_started_at_unix_ms);
  if (remaining > 0) await wait(remaining);
  batch.checks = [];
  for (let cycle = 0; cycle < 2; cycle++) {
    if (cycle) await wait(65_000);
    const check = { cycle: cycle + 1, observed_at_unix_ms: now(), rows: [] }; batch.checks.push(check);
    for (const row of batch.rows) {
      const item = ownPlanningItem(row, (await context.call("planning.item.get", { item_id: row.receipt.item.item_id })).item);
      check.rows.push({ label: row.label, item });
    }
    const old = check.rows.find((row) => row.label === "OLD").item;
    const keep = check.rows.find((row) => row.label === "KEEP").item;
    check.old_archived = old.archived_at_unix_ms > 0 && old.effectively_archived === true && old.revision > batch.rows[0].receipt.item.revision;
    check.keep_active = keep.archived_at_unix_ms === null && keep.effectively_archived === false && keep.revision === batch.rows[1].receipt.item.revision;
    await context.persist();
    if (check.old_archived && check.keep_active) { batch.status = "passed_normal_archive_and_keep_readback"; break; }
    if (!check.keep_active) break;
  }
  if (batch.status !== "passed_normal_archive_and_keep_readback") batch.status = "normal_archive_not_proven";
  batch.list_readbacks = [];
  const ids = new Set(batch.rows.map((row) => row.receipt.item.item_id));
  for (const archive of ["archived", "active"]) {
    const list = await context.call("planning.items.list", { page: { limit: 100 }, filters: { kinds: ["event"], archive } });
    batch.list_readbacks.push({ archive, items: list.items.filter((item) => ids.has(item.item_id)),
      first_page_only: true, more_pages_exist: list.next_cursor !== null });
  }
  await context.persist(); return batch;
}

const realWorkAttempted = new WeakSet();
const taskListQuery = { lifecycle_states: [], terminal_dispositions: [], limit: 50, cursor: null };

export function uniqueNewExecution(before, after) {
  const previous = new Set(before.tasks.map((task) => task.execution_ref));
  const added = after.tasks.filter((task) => !previous.has(task.execution_ref));
  return added.length === 1 && typeof added[0].execution_ref === "string" ? added[0].execution_ref : null;
}

async function observeSubmittedTask(context, before) {
  const after = await context.call("llm.task.list", taskListQuery);
  const executionRef = uniqueNewExecution(before, after);
  if (!executionRef) return { status: "not_uniquely_correlated" };
  const detail = await context.call("llm.task.get", { execution_ref: executionRef });
  return { execution_ref: executionRef, disposition: detail.disposition,
    lifecycle_state: detail.task?.lifecycle_state ?? null, terminal_disposition: detail.task?.terminal_disposition ?? null,
    delivery_state: detail.delivery?.state ?? null, error_code: detail.error?.code ?? null };
}

export async function runRealEducationWork(context) {
  assert.equal(context.options["run-real-workbench"], true, "Explicit real model approval required");
  assert.ok(!context.unknown && !realWorkAttempted.has(context.session), "No model submission replay");
  realWorkAttempted.add(context.session);
  const result = context.report.real_education_work = { ordinary_question: "not_dispatched", generation: "not_dispatched",
    task_terminal_and_saved_artifacts: "requires_original_native_observation_not_inferred_from_click" };
  const readiness = await inspectProviderReadiness(context);
  if (!readiness.ready) {
    result.ordinary_question = "blocked_NoProvider_or_readiness_unknown";
    result.generation = "blocked_NoProvider_or_readiness_unknown";
    await context.persist(); return result;
  }
  const { frame } = await uniqueVisible(context.session, "navigation", "研究阅读视图");
  const sidebar = frame.getByRole("complementary", { name: "随读问答", exact: true });
  await sidebar.getByRole("textbox", { name: "随读问题", exact: true }).fill("请用两句中文概括当前页面的核心内容。不要调用外部搜索或生成文件。");
  const send = sidebar.getByRole("button", { name: "发送", exact: true });
  assert.ok(await send.isEnabled());
  const previousAnswers = await sidebar.locator(".rr-chat-assistant").count();
  const beforeQuestion = await context.call("llm.task.list", taskListQuery);
  result.ordinary_question = "dispatching_once"; await context.persist();
  try {
    await send.click({ timeout: 10_000 }); result.ordinary_question = "clicked_once_terminal_unverified";
    context.report.restrictions.model_requests_dispatched = "at_most_two_UI_submissions_not_native_confirmed";
    await context.persist();
    // A new visible response is UI evidence, not the native Task receipt or an older answer.
    await sidebar.locator(".rr-chat-assistant").nth(previousAnswers).waitFor({ state: "visible", timeout: 180_000 });
    result.ordinary_question = "new_answer_visible_in_UI";
    result.ordinary_question_ui = await sidebar.locator(".rr-chat-messages, [role=alert]").allTextContents();
  } catch {
    result.ordinary_question = "answer_not_observed_no_resubmit";
    result.ordinary_question_task = await observeSubmittedTask(context, beforeQuestion);
    await context.persist(); return result;
  }
  result.ordinary_question_task = await observeSubmittedTask(context, beforeQuestion);
  // Generation uses only an already prepared/confirmed source and scope, never invents one.
  await frame.getByRole("button", { name: "阅读总览", exact: true }).click({ timeout: 10_000 });
  const disclosure = frame.locator("details.rr-disclosure").filter({ has: frame.getByText("研究任务草稿", { exact: true }) });
  assert.equal(await disclosure.count(), 1);
  if (await disclosure.getAttribute("open") === null) await disclosure.locator("summary").click({ timeout: 10_000 });
  await frame.getByRole("checkbox", { name: "请求外部文献检索", exact: true }).uncheck({ timeout: 10_000 });
  const generate = frame.getByRole("button", { name: "提交研究任务", exact: true });
  if (!await generate.isEnabled()) { result.generation = "not_dispatched_source_scope_or_grant_not_ready"; await context.persist(); return result; }
  const beforeGeneration = await context.call("llm.task.list", taskListQuery);
  const historyEntries = frame.locator(".rr-task-history-list > li");
  const previousEntries = await historyEntries.count();
  result.generation = "dispatching_once"; await context.persist();
  try {
    await generate.click({ timeout: 10_000 }); result.generation = "clicked_once_terminal_unverified";
    await historyEntries.nth(previousEntries).getByText("交付已确认", { exact: true })
      .waitFor({ state: "visible", timeout: 210_000 });
    result.generation = "delivery_confirmed_in_UI";
  } catch { result.generation = "delivery_not_observed_no_resubmit"; }
  result.generation_task = await observeSubmittedTask(context, beforeGeneration);
  await context.persist(); return result;
}

export async function readNotebookDocument(context, documentId) {
  assert.ok(typeof documentId === "string" && documentId.length > 0);
  const inspected = await context.call("notebook.inspect");
  assert.equal(inspected.scope_token.owner_person_id, context.report.identity.person_id);
  assert.equal(inspected.scope_token.workspace_id, context.report.identity.personal_workspace_id);
  return context.call("notebook.get", { scope_token: inspected.scope_token, document_id: documentId });
}

// Caller first presses the real Play UI, then supplies the real Pause UI action.
export async function observeMediaTimeline(frame, pause, wait = native.delay) {
  const media = frame.locator("video, audio"); assert.equal(await media.count(), 1, "Unique rendered media element required");
  const read = () => media.evaluate((element) => ({ time: element.currentTime, paused: element.paused,
    ready_state: element.readyState, error_code: element.error?.code ?? null, duration: Number.isFinite(element.duration) ? element.duration : null }));
  const first = await read(); await wait(1200); const second = await read();
  await pause(); const stopped = await read(); await wait(1200);
  const third = { ...await read(), pause_time: stopped.time };
  const samples = [first, second, third], verdict = timelineVerdict(samples);
  assert.ok(verdict.playing_time_advanced && verdict.paused_time_stable, "Real WebView playback/pause evidence required");
  return { samples, verdict, audio_listening: "user_confirmation_required", release: "not_yet_observed" };
}

export async function startCoreSession(options) {
  const source = await inspectU104GuestSource(workspace);
  assert.ok(same(options.data, source.source_data_root) && same(options.profile, source.source_webview_roots[0]));
  assert.ok(same(options["source-evidence"], source.source_report_path), "Exact reviewed U104 source required");
  const receipt = await json(options["package-receipt"]);
  assert.equal(receipt.status, "installed"); assert.ok(same(receipt.target_root, options.program));
  assert.match(receipt.build_id, /^[a-f0-9]{64}$/u); assert.match(receipt.manifest_sha256, /^[a-f0-9]{64}$/u);
  const part = relative(resolve(workspace, ".validation"), resolve(options.output));
  assert.ok(part && part !== ".." && !part.startsWith(`..${sep}`) && !isAbsolute(part), "Fresh validation output required");
  for (const protectedRoot of [options.program, options.data, options.profile]) {
    const nested = relative(resolve(protectedRoot), resolve(options.output));
    assert.ok(nested === ".." || nested.startsWith(`..${sep}`) || isAbsolute(nested), "Output cannot be inside source roots");
  }
  for (const path of [options.program, options.data, options.profile]) await ordinaryPath(path, "directory");
  await ordinaryPath(resolve(options.program, "yichen.exe"), "file");
  process.env.YICHEN_PLAYWRIGHT_PACKAGE = options.playwright; native.assertNativePrerequisites();
  const cold = () => native.observeScopedCold({ installation: options.program, data: options.data, oldWebview: options.profile });
  const preflight = await cold(); assert.ok(coldEnough(preflight), "U104 current cold proof required");
  await mkdir(options.output);
  const report = { schema_version: 1, kind: "current_release_single_app", status: "running", commands: [],
    source_evidence: options["source-evidence"], package_receipt: options["package-receipt"],
    build_id: receipt.build_id, manifest_sha256: receipt.manifest_sha256,
    program: options.program, data: options.data, profile: options.profile, preflight_cold: preflight,
    restrictions: { identity_creation: false, model_requests_dispatched: 0, forced_termination: false, replay: false },
    gaps: ["Formula recalculation requires actual spreadsheet UI values 25 then 33 and native saved readback.",
      options["run-real-workbench"] ? "Model results require recorded UI and original native Task evidence."
        : "Education generation/questions not submitted in observation-only mode.",
      "OS picker saves and actual media loading/play/release need real UI evidence.",
      "No planning archival success inferred from absence of F23; no forced maintenance or clock advance."] };
  let saving = Promise.resolve();
  const persist = () => { const data = JSON.stringify(report, null, 2); saving = saving.then(() => writeFile(resolve(options.output, "report.json"), data)); return saving; };
  const peer = { dataRoot: options.data, profile: options.profile, temp: resolve(options.output, "temp") };
  await mkdir(peer.temp);
  const plan = { runtime_roots: Object.fromEntries([["beichen", "beichen-sidecar"], ["workbench", "llm-workbench-sidecar"], ["postgres", "postgresql"]]
    .map(([key, directory]) => [key, { path: resolve(options.program, "runtime", directory) }])) };
  const port = await native.availablePort();
  const owned = native.startOwned(resolve(options.program, "yichen.exe"), [], { cwd: options.program,
    env: childEnvironment(plan, peer, port) }, options.output, "app");
  report.process = owned.row; report.cdp_port = port; await persist();
  const context = { options, source, receipt, owned, report, persist, cold, session: null, unknown: false };
  context.call = async (command, payload = {}) => {
    assert.ok(commands.has(command) && !context.unknown, "Unknown original command must not be replayed");
    try { return await native.invoke(context.session, commands.get(command), command, payload); }
    catch (error) { if (nativeOutcomeUnknown(command, payload, error)) context.unknown = true; throw error; }
    finally { await persist(); }
  };
  // Return owned lifecycle before connect/login: callers can retain and settle every failure.
  return context;
}

export async function authenticateCoreSession(context) {
  const { options, report, owned, source, receipt, call } = context;
  context.session = await native.connectNative(report.cdp_port, report, owned, "http://tauri.localhost/");
  context.session.persistObservation = context.persist;
  const locked = await call("identity.auth_status"); assert.equal(locked.phase, "locked"); assert.equal(locked.identity_count, 1);
  const credential = await json(resolve(options.data, "../synthetic-identity-private.json"), 1024);
  let login;
  try { login = await call("identity.login", { account_name: "mainline-f14", passphrase: credential.passphrase }); }
  finally { credential.passphrase = undefined; }
  assert.equal(login.device_created, false); assert.equal(login.status.phase, "authenticated");
  assert.equal(login.status.session_kind, "formal_device");
  for (const key of ["person_id", "personal_workspace_id"]) assert.equal(login.status[key], source.identity[key]);
  report.identity = { person_id: login.status.person_id, personal_workspace_id: login.status.personal_workspace_id,
    device_id: login.status.device_id, device_created: false };
  const location = await call("desktop.version_maintenance", { operation: "status" });
  assert.equal(location.release.build_id, receipt.build_id);
  for (const [key, path] of [["program_root", options.program], ["installation_root", options.program], ["data_root", options.data]]) assert.ok(same(location[key], path));
  report.native_location = location;
  report.notebook = await call("notebook.inspect");
  assert.equal(report.notebook.scope_token.owner_person_id, report.identity.person_id);
  assert.equal(report.notebook.scope_token.workspace_id, report.identity.personal_workspace_id);
  report.component_catalog = await call("component.catalog");
  report.component_instances = await call("component.instance_list");
  // Do not persist the embed URL: its fragment contains a bearer grant.
  try {
    const embed = await call("beichen.frontend_embed_info", { force: false });
    const url = new URL(embed.url); assert.equal(url.hostname, "127.0.0.1");
    report.beichen = { frontend_loopback: true, model_request_dispatched: false };
  } catch (error) {
    if (nativeOutcomeUnknown("beichen.frontend_embed_info", { force: false }, error)) throw error;
    report.beichen = { status: "readiness_rejected_not_functionally_verified", failure: failure(error) };
  }
  await inspectProviderReadiness(context);
  await context.persist();
}

export async function finishCoreSession(context) {
  const { report, owned, options, session } = context;
  if (session && !context.unknown && !owned.row.exit) {
    try { await native.normalExit(session, options.output, "normal-exit"); report.normal_exit_observed = true; }
    catch (error) { report.exit_failure = failure(error); }
  }
  report.output_completion = await native.waitForOwnedCompletion(owned, { timeoutMs: 30_000 });
  if (report.normal_exit_observed && report.output_completion.complete) report.postflight_cold = await context.cold();
  report.f23 = extractF23(await readFile(resolve(options.output, "app.stderr.log"), "utf8"));
  report.status = report.normal_exit_observed && report.output_completion.complete && coldEnough(report.postflight_cold)
    && !context.unknown && !report.failure ? "completed_with_explicit_gaps" : "HOLD";
  await context.persist();
  return report;
}

export async function main(args = process.argv.slice(2)) {
  const options = parseArguments(args); let context;
  try {
    context = await startCoreSession(options);
    await authenticateCoreSession(context);
    await createPlanningFixtures(context);
    await openCoreWindows(context.session, context.report, context.persist);
    await snapshotRealms(context.session, options.output, "opened");
    try { context.report.education_ui = await inspectEducationUi(context.session); }
    catch { context.report.education_ui = { status: "not_verified_requires_live_realm_inspection" }; }
    await context.persist();
    if (options.observeSeconds) await native.delay(options.observeSeconds * 1000);
    if (options["run-real-workbench"]) await runRealEducationWork(context);
    await checkPlanningFixtures(context);
    context.report.final_realms = await snapshotRealms(context.session, options.output, "final");
  } catch (error) {
    if (!context) throw error;
    context.report.failure = failure(error); await context.persist();
  } finally { if (context) await finishCoreSession(context); }
  console.log(JSON.stringify({ status: context.report.status, report: resolve(options.output, "report.json") }));
  process.exitCode = context.report.status === "HOLD" ? 2 : 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href)
  main().catch(() => { console.error("current_release_core.preparation_failed_no_replay"); process.exitCode = 2; });
