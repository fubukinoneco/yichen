import { createHash, randomBytes } from "node:crypto";
import { lstat, mkdir, mkdtemp, realpath, writeFile } from "node:fs/promises";
import { basename, dirname, isAbsolute, join, parse, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { pathKey } from "./native-session.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
const nonce = () => randomBytes(12).toString("hex");
const hash = (value) => createHash("sha256").update(typeof value === "string" ? value : JSON.stringify(value)).digest("hex");
const requireFact = (condition, code) => { if (!condition) throw new Error(`isolated_owner.${code}`); };
const safeCode = (value) => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(value) ? value : null;
const clone = (value) => structuredClone(value);
const GOVERNANCE = Object.freeze({ tool_approval_settings: "governance_tool_approval_settings", proposal_create: "governance_proposal_create",
  credential_override_adopt: "governance_credential_override_adopt", proposal_get: "governance_proposal_get", settings_page: "governance_settings_page" });
let notebookModel;
let localFilesModel;
export const LOCAL_FILES_LIMITS = Object.freeze({ observation_ms: 120_000, native_calls: 96, pages_total: 64,
  pages_per_directory: 32, page_size: 64, preview_bytes: 128 });
const LOCAL_FILES_ARGUMENTS = Object.freeze({ local_files_view_open: ["windowKey"], local_files_view_home: ["view"],
  local_files_roots: ["view"], local_files_enter_root: ["rootId", "view"], local_files_list: ["view", "request"],
  local_files_qualify: ["view", "request"], local_files_view_navigate: ["view", "directoryRef"],
  local_files_view_navigate_display: ["view", "selector"], local_files_view_refresh: ["view"], local_files_view_parent: ["view"],
  local_files_view_close: ["view"], local_files_window_close: ["windowKey"],
  local_files_read_preview: ["view", "entryRef", "expectedRevision", "maxBytes"] });

export async function loadNotebookModel() {
  notebookModel ??= (async () => {
    const { build } = await import("esbuild");
    const directory = await mkdtemp(join(workspace, ".validation/isolated-notebook-model-")), outfile = join(directory, "document-model.mjs");
    await build({ absWorkingDir: workspace, entryPoints: ["apps/yichen-desktop-ui/src/tools/document-core/document-model.ts"],
      bundle: true, outfile, platform: "node", format: "esm", packages: "external", logLevel: "silent" });
    return import(pathToFileURL(outfile).href);
  })();
  return notebookModel;
}

export async function loadLocalFilesRuntime() {
  localFilesModel ??= (async () => {
    const { build } = await import("esbuild");
    const directory = await mkdtemp(join(workspace, ".validation/isolated-local-files-runtime-"));
    const outfile = join(directory, "local-files-runtime.mjs");
    await build({ absWorkingDir: workspace, entryPoints: ["apps/yichen-desktop-ui/src/platform/local-files-runtime.ts"],
      bundle: true, outfile, platform: "node", format: "esm", packages: "external", logLevel: "silent" });
    return import(pathToFileURL(outfile).href);
  })();
  return localFilesModel;
}

// Local file commands take their declared raw camelCase arguments, never a CommandEnvelope or a renderer actor/path.
export async function invokeOwnerLocalFiles(context, command, args, { timeoutMs = 20_000 } = {}) {
  const keys = Object.hasOwn(LOCAL_FILES_ARGUMENTS, command) ? LOCAL_FILES_ARGUMENTS[command] : null;
  requireFact(keys && args && typeof args === "object" && !Array.isArray(args)
    && Object.keys(args).every((key) => keys.includes(key))
    && (command === "local_files_view_open" || keys.every((key) => Object.hasOwn(args, key))), "local_files_raw_arguments_invalid");
  requireFact(!context.closed && !context.unknown && !context.ownerHold, "local_files_call_not_safe");
  requireFact(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 20_000, "local_files_deadline_invalid");
  if (command === "local_files_read_preview") requireFact(args.maxBytes === LOCAL_FILES_LIMITS.preview_bytes,
    "local_files_preview_bound_invalid");
  const row = { command, local_observation_id: nonce(), protocol: "existing_raw_tauri_local_files_args",
    started_at_unix_ms: Date.now(), outcome: "unknown", stage: "submitted", business_replay_performed: false };
  (context.report.owner_local_files_commands ??= []).push(row); await context.persist();
  let timer, timedOut = false;
  try {
    const pending = context.peer.page.evaluate(async ({ command, args }) => {
      try {
        const result = await window.__TAURI_INTERNALS__.invoke(command, args);
        if (command === "local_files_read_preview") {
          const bytes = result instanceof ArrayBuffer ? Array.from(new Uint8Array(result))
            : ArrayBuffer.isView(result) ? Array.from(new Uint8Array(result.buffer, result.byteOffset, result.byteLength))
            : Array.isArray(result) ? result : null;
          return bytes && bytes.length <= args.maxBytes && bytes.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255)
            ? { result: bytes } : { binary_invalid: true };
        }
        return { result };
      } catch (error) {
        return { rejected: true, code: typeof error === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(error)
          ? error : "isolated_owner.local_files_rejection_unknown" };
      }
    }, { command, args });
    const observed = pending.then((reply) => {
      if (timedOut) {
        row.late_result = { status: reply?.rejected ? "rejected" : "result_observed_requires_binding_review", code: safeCode(reply?.code) };
        Promise.resolve(context.persist()).catch(() => {});
      }
      return reply;
    }, () => {
      if (timedOut) { row.late_result = { status: "transport_unknown" }; Promise.resolve(context.persist()).catch(() => {}); }
      return { transport_unknown: true };
    });
    const reply = await Promise.race([observed, new Promise((_, reject) => {
      timer = setTimeout(() => { timedOut = true; row.stage = "timed_out_unknown";
        reject(new Error("isolated_owner.local_files_outcome_unknown_no_replay")); }, timeoutMs);
    })]);
    clearTimeout(timer);
    requireFact(reply?.transport_unknown !== true && reply?.binary_invalid !== true && reply && typeof reply === "object", "local_files_result_unconfirmed_no_replay");
    if (reply.rejected) {
      row.outcome = "rejected"; row.code = safeCode(reply.code); row.stage = "original_rejection_observed";
      throw Object.assign(new Error(row.code ?? "isolated_owner.local_files_rejection_unknown"), { semantic: true });
    }
    requireFact(Object.hasOwn(reply, "result"), "local_files_result_missing_no_replay");
    row.outcome = "succeeded"; row.stage = "original_result_observed"; return reply.result;
  } catch (error) {
    if (error.semantic !== true) { context.unknown = true; context.report.status = "HOLD"; }
    throw error;
  } finally { clearTimeout(timer); row.elapsed_ms = Date.now() - row.started_at_unix_ms; await context.persist(); }
}

// These existing governance commands take raw { request } arguments, not an IPC command envelope.
export async function invokeOwnerGovernance(context, action, payload, { readonly = false, timeoutMs = 60_000 } = {}) {
  requireFact(Object.hasOwn(GOVERNANCE, action) && !context.closed && (!context.unknown || readonly)
    && (!context.ownerHold || readonly), "governance_call_not_safe");
  requireFact(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 90_000, "governance_deadline_invalid");
  const command = GOVERNANCE[action];
  const row = { command, local_observation_id: nonce(), protocol: "existing_raw_tauri_governance_request",
    started_at_unix_ms: Date.now(), outcome: "unknown", stage: "submitted", business_replay_performed: false };
  (context.report.owner_governance_commands ??= []).push(row); await context.persist();
  let timer, timedOut = false;
  try {
    const pending = context.peer.page.evaluate(async ({ command, payload }) => {
      try { return { result: await window.__TAURI_INTERNALS__.invoke(command, payload === undefined ? undefined : { request: payload }) }; }
      catch (error) {
        return { rejected: true, code: typeof error === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(error) ? error : "isolated_owner.governance_rejection_unknown" };
      }
    }, { command, payload });
    const observed = pending.then((reply) => {
      if (timedOut) {
        row.late_result = { status: reply.rejected ? "rejected" : "result_observed_requires_business_binding_review", code: safeCode(reply.code), observed_at_unix_ms: Date.now() };
        Promise.resolve(context.persist()).catch(() => {});
      }
      return reply;
    }, () => {
      if (timedOut) { row.late_result = { status: "transport_unknown", observed_at_unix_ms: Date.now() }; Promise.resolve(context.persist()).catch(() => {}); }
      return { transport_unknown: true };
    });
    const reply = await Promise.race([observed, new Promise((_, reject) => {
      timer = setTimeout(() => { timedOut = true; row.stage = "timed_out_unknown"; reject(new Error("isolated_owner.governance_outcome_unknown_no_replay")); }, timeoutMs);
    })]);
    requireFact(reply.transport_unknown !== true, "governance_transport_unknown_no_replay");
    if (reply.rejected) {
      row.outcome = "rejected"; row.code = reply.code; row.stage = "original_rejection_observed";
      throw Object.assign(new Error(reply.code), { semantic: true });
    }
    row.outcome = "succeeded"; row.stage = "original_result_observed";
    return reply.result;
  } catch (error) {
    if (error.semantic !== true) { context.unknown = true; context.report.status = "HOLD"; }
    throw error;
  } finally { clearTimeout(timer); row.elapsed_ms = Date.now() - row.started_at_unix_ms; await context.persist(); }
}

async function sameOwner(context, ports) {
  const expected = context.report.identity;
  requireFact(expected?.session_kind === "formal_device" && !context.closed && !context.unknown && !context.ownerHold,
    "normal_known_owner_required");
  requireFact(context.report.tasks.every((task) => task.stage === "terminal_acknowledged" && task.acknowledged === true
    && ["completed", "failed", "cancelled"].includes(task.terminal)), "unsettled_conversation_blocks_owner_write");
  const auth = await ports.call("identity_auth_status", "identity.auth_status", {}, { readonly: true, timeoutMs: 10_000 });
  requireFact(auth.phase === "authenticated" && auth.session_kind === "formal_device"
    && ["person_id", "device_id", "personal_workspace_id"].every((field) => auth[field] === expected[field]), "owner_identity_changed");
}

function validateRuntime(context, value) {
  requireFact(value?.phase === "normal_ready" && value.person_id === context.report.identity.person_id && value.worker_mode === "normal"
    && Number.isSafeInteger(value.worker_generation) && value.worker_generation > 0
    && Number.isSafeInteger(value.identity_epoch) && value.identity_epoch > 0, "runtime_not_normal_ready");
}

function validateHubIdle(value) {
  requireFact(value?.accepting_events === true && ["active_runs", "queued_runs", "waiting_runs", "response_queue_size"]
    .every((field) => value[field] === 0), "hub_not_explicitly_idle");
  return { accepting_events: true, active_runs: 0, queued_runs: 0, waiting_runs: 0, response_queue_size: 0 };
}

async function idle(context, ports, record, slot) {
  const observation = { observed_at_utc: new Date().toISOString(), status: "checking",
    concurrency_boundary: "Non-atomic read snapshots; unchanged native owners retain arbitration. No concurrent harness model submission is allowed." };
  record[slot] = observation;
  await sameOwner(context, ports);
  const runtime = await ports.call("beichen_runtime_status", "beichen.runtime_status", {}, { readonly: true, timeoutMs: 10_000 });
  observation.runtime = { owner_matches: runtime?.person_id === context.report.identity.person_id,
    identity_epoch: Number.isSafeInteger(runtime?.identity_epoch) ? runtime.identity_epoch : null,
    worker_generation: Number.isSafeInteger(runtime?.worker_generation) ? runtime.worker_generation : null,
    worker_mode: safeCode(runtime?.worker_mode), phase: safeCode(runtime?.phase), diagnostic_code: safeCode(runtime?.diagnostic_code) };
  validateRuntime(context, runtime);
  const health = await ports.front("/api/health");
  observation.hub = { accepting_events: health?.hub?.accepting_events === true,
    ...Object.fromEntries(["active_runs", "queued_runs", "waiting_runs", "response_queue_size"]
      .map((field) => [field, Number.isSafeInteger(health?.hub?.[field]) ? health.hub[field] : null])) };
  validateHubIdle(health?.hub);
  let cursor = null, taskCount = 0, pages = 0;
  observation.workbench = { complete_bounded_listing: false, observed_terminal_tasks: 0, pages: 0, nonterminal_tasks_observed: 0 };
  do {
    requireFact(pages++ < 4, "workbench_idle_listing_bound_exceeded");
    const result = await ports.bridge("tasks", ["--limit", "50", ...(cursor ? ["--cursor", cursor] : [])]);
    requireFact(result?.schema_version === "2.0" && Array.isArray(result.tasks) && result.tasks.length <= 50
      && (result.next_cursor === null || typeof result.next_cursor === "string"), "workbench_idle_listing_unavailable");
    observation.workbench.pages = pages;
    observation.workbench.nonterminal_tasks_observed += result.tasks.filter((task) => task.lifecycle_state !== "terminal").length;
    requireFact(result.tasks.every((task) => task.lifecycle_state === "terminal"), "workbench_nonterminal_task_blocks_owner_write");
    taskCount += result.tasks.length; cursor = result.next_cursor;
  } while (cursor);
  observation.workbench.observed_terminal_tasks = taskCount; observation.workbench.complete_bounded_listing = true;
  observation.status = "idle_observed"; return observation;
}

function ownerPassword(context) {
  requireFact(typeof context.privateAuth?.passphrase === "string" && context.privateAuth.passphrase.length > 0, "private_new_identity_password_unavailable");
  return context.privateAuth.passphrase;
}

function noteRows(value) {
  requireFact(Array.isArray(value?.rows) && value.rows.length === 6 && value.total === 6
    && new Set(value.rows.map((row) => row.field_key)).size === 6, "active_note_read_shape_invalid");
  const row = value.rows.find((item) => item.field_key === "temporary_memo");
  requireFact(row && typeof row.content === "string" && Number.isSafeInteger(row.revision) && row.revision >= 0, "active_note_target_invalid");
  return row;
}

async function readActiveNotes(context, ports, record, phase, expectedRuntime) {
  const command = "xingshi.formal.notebook.read", pauses = [250, 500];
  const observations = record.notebook_reads ??= [];
  for (let attempt = 0; attempt < 3; attempt++) {
    const journal = context.report.commands, before = Array.isArray(journal) ? journal.length : -1;
    const observed = { phase, attempt: attempt + 1, outcome: "submitted" };
    observations.push(observed);
    try {
      const value = await ports.call("xingshi_formal_notebook_read", command, {}, { readonly: true });
      observed.outcome = "succeeded";
      return value;
    } catch (error) {
      const row = before >= 0 && context.report.commands === journal && journal.length === before + 1 ? journal[before] : null;
      const busy = error?.semantic === true && error.commandBindingValid === false
        && error.message === `${command}: beichen.operation_busy`
        && row?.command === command && row.outcome === "rejected" && row.stage === "submitted"
        && row.code === "beichen.operation_busy" && !Object.hasOwn(row, "late_result")
        && row.timed_out !== true && row.timeout !== true;
      observed.outcome = busy ? "known_busy" : "failed_or_unknown";
      if (!busy || attempt === 2) throw error;
      observed.wait_ms = pauses[attempt];
      await context.persist();
      await (ports.pause ?? (ms => new Promise(done => setTimeout(done, ms))))(pauses[attempt]);
      await sameOwner(context, ports);
      const runtime = await ports.call("beichen_runtime_status", "beichen.runtime_status", {}, { readonly: true, timeoutMs: 10_000 });
      validateRuntime(context, runtime);
      requireFact(runtime.identity_epoch === expectedRuntime.identity_epoch && runtime.worker_generation === expectedRuntime.worker_generation,
        "active_note_read_scope_changed_no_retry");
    }
  }
}

function proposalReceipt(value) {
  return { proposal_id: value.proposal_id, kind: value.kind, state: value.state, candidate_sha256: value.candidate_sha256,
    candidate_byte_length: value.candidate_byte_length, base_revision: value.base_revision, governance_revision: value.governance_revision };
}

async function notebookOwner(context, ports, record) {
  await idle(context, ports, record, "idle_before");
  const model = await (ports.loadNotebook ?? loadNotebookModel)();
  const scope = await ports.call("notebook_native_command", "notebook.inspect", {}, { readonly: true });
  requireFact(scope.store_version === 2 && scope.scope_token?.owner_person_id === context.report.identity.person_id
    && scope.scope_token?.workspace_id === context.report.identity.personal_workspace_id && typeof scope.scope_token.auth_epoch === "string", "notebook_owner_scope_mismatch");
  const marker = `ISOLATED_NOTEBOOK_20261104_${nonce()}`;
  const document = model.newDocument("Isolated owner acceptance 20261104", { header: [], main: [{ value: marker }], footer: [] });
  model.validateDocument(document);
  const operationId = `isolated-notebook-${nonce()}`;
  record.document_id = document.id; record.operation_id = operationId; record.synthetic_content_sha256 = hash(marker);
  record.mutation_started = true; record.phase = "commit_dispatch_attempted"; await context.persist();
  const saved = await ports.call("notebook_native_command", "notebook.commit", { scope_token: scope.scope_token, operation_id: operationId,
    document_id: document.id, expected_revision: null, document, draft_id: null, draft_generation: null });
  model.validateDocument(saved.document);
  requireFact(saved.receipt?.operation_id === operationId && saved.receipt.document_id === document.id
    && saved.receipt.revision === 1 && saved.document.revision === 1 && saved.document.id === document.id, "notebook_commit_receipt_invalid");
  record.receipt = clone(saved.receipt); record.phase = "commit_acknowledged"; await context.persist();
  const readback = await ports.call("notebook_native_command", "notebook.get", { scope_token: scope.scope_token, document_id: document.id }, { readonly: true });
  model.validateDocument(readback);
  const original = await ports.call("notebook_native_command", "notebook.operation_get", { scope_token: scope.scope_token, operation_id: operationId }, { readonly: true });
  requireFact(isDeepStrictEqual(readback, saved.document) && isDeepStrictEqual(original, saved), "notebook_original_receipt_or_content_changed");
  record.phase = "original_operation_and_document_read_back"; record.document_sha256 = hash(readback);
  record.document_revision = readback.revision; record.original_operation_queried_not_replayed = true;
  record.app_reopen_claimed = false; record.render_or_editor_claimed = false;
  return { document_id: document.id, operation_id: operationId, revision: readback.revision, saved_and_read_back: true, app_reopen_claimed: false };
}

async function activeNoteRestart(context, ports, record) {
  await idle(context, ports, record, "idle_before");
  // Match the normal UI prerequisite; the native save still reauthenticates its exact candidate.
  const authorization = await ports.governance("tool_approval_settings", undefined, { readonly: true });
  const hint = authorization?.protected_actor_hint;
  record.reauthentication_eligibility = { source: "governance_tool_approval_settings",
    schema_version: hint?.schema_version === 1 ? 1 : null, reauth_available: hint?.reauth_available === true,
    actor_hint_valid: typeof hint?.actor_person_id === "string" && hint.actor_person_id.length > 0 && hint.actor_person_id.length <= 512 };
  requireFact(record.reauthentication_eligibility.schema_version === 1 && record.reauthentication_eligibility.reauth_available
    && record.reauthentication_eligibility.actor_hint_valid, "normal_bound_governance_reauthentication_unavailable");
  const password = ownerPassword(context);
  const before = await readActiveNotes(context, ports, record, "before_save", record.idle_before.runtime);
  const previous = noteRows(before), content = `ISOLATED_ACTIVE_NOTE_20261104_${nonce()}`, reason = null;
  record.field_key = "temporary_memo"; record.before_revision = previous.revision; record.before_content_sha256 = hash(previous.content);
  record.expected_content_sha256 = hash(content); record.mutation_started = true; record.phase = "note_save_dispatch_attempted"; await context.persist();
  const saved = await ports.call("xingshi_formal_notebook_save", "xingshi.formal.notebook.save", {
    field_key: "temporary_memo", content, reason, expected_revision: previous.revision, password });
  const accepted = noteRows(saved.result);
  requireFact(saved.result.applied === true && isDeepStrictEqual(saved.result.row, accepted)
    && accepted.content === content && accepted.reason === reason && accepted.revision === previous.revision + 1
    && /^[a-f0-9]{64}$/.test(saved.candidate_sha256 ?? "") && typeof saved.reauth_receipt_id === "string" && saved.reauth_receipt_id.length > 0,
  "active_note_save_receipt_invalid");
  requireFact(["native_identity_login_v1", "governance_password_v1"].includes(saved.authentication_source?.kind), "active_note_authentication_source_missing");
  if (saved.authentication_source.kind === "native_identity_login_v1") requireFact(
    saved.authentication_source.formal_identity_person_id === context.report.identity.person_id
      && saved.authentication_source.device_id === context.report.identity.device_id, "active_note_native_reauthentication_owner_mismatch");
  record.save_receipt = { candidate_sha256: saved.candidate_sha256, reauth_receipt_id: saved.reauth_receipt_id,
    authentication_source_kind: saved.authentication_source.kind, revision: accepted.revision }; record.phase = "note_save_acknowledged"; await context.persist();
  const immediate = await readActiveNotes(context, ports, record, "after_save", record.idle_before.runtime);
  requireFact(isDeepStrictEqual(noteRows(immediate), accepted), "active_note_immediate_readback_changed");
  const untouched = (value) => value.rows.filter((row) => row.field_key !== "temporary_memo");
  requireFact(isDeepStrictEqual(untouched(before), untouched(immediate)), "unrelated_active_note_field_changed_before_restart");
  const beforeRestart = await idle(context, ports, record, "idle_before_restart");
  record.phase = "normal_restart_dispatch_attempted"; await context.persist();
  const restarted = await ports.call("beichen_restart", "beichen.restart", { mode: "normal" }, { timeoutMs: 90_000 });
  requireFact(Number.isSafeInteger(restarted.operating_system_pid) && restarted.operating_system_pid > 0, "normal_restart_receipt_invalid");
  record.restart_receipt = { operating_system_pid: restarted.operating_system_pid, mode: "normal", original_dispatch_count: 1 };
  record.phase = "normal_restart_acknowledged"; await context.persist();
  const now = ports.now ?? Date.now, pause = ports.pause ?? ((ms) => new Promise((done) => setTimeout(done, ms)));
  const deadline = now() + 90_000; let ready = null;
  for (let observation = 0; observation < 45 && now() < deadline; observation++) {
    const status = await ports.call("beichen_runtime_status", "beichen.runtime_status", {}, { readonly: true, timeoutMs: Math.max(1, Math.min(10_000, deadline - now())) });
    (record.restart_observations ??= []).push({ phase: status.phase, worker_generation: status.worker_generation, diagnostic_code: safeCode(status.diagnostic_code) });
    if (status.person_id !== context.report.identity.person_id || ["failed", "repair_ready", "starting_repair"].includes(status.phase)) throw new Error("isolated_owner.normal_restart_failed_or_owner_changed");
    if (status.phase === "normal_ready") { validateRuntime(context, status); ready = status; break; }
    await pause(Math.min(2000, Math.max(1, deadline - now())));
  }
  requireFact(ready && ready.worker_generation > beforeRestart.runtime.worker_generation
    && ready.identity_epoch === beforeRestart.runtime.identity_epoch, "new_normal_worker_not_observed_no_restart_retry");
  record.phase = "new_normal_worker_ready";
  const frontend = await ports.reacquireFrontend();
  requireFact(frontend.native_embed_grant_observed === true, "fresh_native_frontend_grant_not_observed"); validateHubIdle(frontend.health?.hub);
  record.frontend_grant_reacquired_after_restart = true;
  const after = await readActiveNotes(context, ports, record, "after_restart", ready);
  requireFact(isDeepStrictEqual(noteRows(after), accepted), "active_note_content_or_revision_changed_after_restart");
  requireFact(isDeepStrictEqual(untouched(before), untouched(after)), "unrelated_active_note_field_changed");
  record.phase = "note_read_back_after_normal_restart"; record.after_revision = noteRows(after).revision; record.after_content_sha256 = hash(noteRows(after).content);
  record.worker_generation_before = beforeRestart.runtime.worker_generation; record.worker_generation_after = ready.worker_generation;
  record.untouched_fields_preserved = true; record.app_reopen_claimed = false;
  return { field_key: "temporary_memo", revision: record.after_revision, value_and_revision_preserved: true, normal_worker_generation_changed: true,
    frontend_grant_reacquired: true, app_reopen_claimed: false };
}

function assertBasicPersona(value) {
  requireFact(typeof value?.persona?.personality === "string" && Array.isArray(value.persona.work_modes) && value.persona.work_modes.length > 0
    && value.persona.work_modes.every((row) => Number.isSafeInteger(row.mode_id) && row.mode_id > 0 && typeof row.title === "string" && typeof row.prompt === "string")
    && new Set(value.persona.work_modes.map((row) => row.mode_id)).size === value.persona.work_modes.length
    && value.appearance && typeof value.appearance.ai_name === "string" && /^[a-f0-9]{64}$/.test(value.basic_persona_revision ?? ""), "basic_persona_source_invalid");
}

const modeMap = (rows) => Object.fromEntries(rows.map((row) => [row.mode_id, { mode_id: row.mode_id, title: row.title, prompt: row.prompt }]));

async function personaName(context, ports, record) {
  const password = ownerPassword(context);
  await idle(context, ports, record, "idle_before");
  const authorization = await ports.governance("tool_approval_settings", undefined, { readonly: true });
  const hint = authorization?.protected_actor_hint;
  requireFact(hint?.reauth_available === true && typeof hint.actor_person_id === "string" && /^PID_[A-Za-z0-9][A-Za-z0-9_-]{0,123}$/.test(hint.actor_person_id),
    "normal_bound_governance_reauthentication_unavailable");
  record.reauthentication_actor_from_protected_hint = true;
  const before = await ports.front("/api/hub/settings?include_prompt_preview=false"); assertBasicPersona(before);
  const mode = await ports.call("beichen_settings_work_mode_read", "beichen.settings.work_mode.read", {}, { readonly: true });
  requireFact(typeof mode.scope_key === "string" && mode.scope_key && Number.isSafeInteger(mode.target_work_mode_id)
    && before.persona.work_modes.some((row) => row.mode_id === mode.target_work_mode_id), "current_work_mode_scope_unavailable");
  const aiName = `Isolated acceptance ${nonce().slice(0, 8)}`;
  const basic = { appearance: { ai_name: aiName, avatar_data_url: before.appearance.avatar_data_url ?? null }, personality: before.persona.personality,
    work_modes: before.persona.work_modes.map(({ mode_id, title, prompt }) => ({ mode_id, title, prompt })),
    work_mode_selection: { scope_key: mode.scope_key, mode_id: mode.target_work_mode_id }, expected_base_revision: before.basic_persona_revision };
  record.before_revision = before.basic_persona_revision; record.requested_ai_name_sha256 = hash(aiName);
  record.only_requested_change = "appearance.ai_name"; record.mutation_started = true; record.phase = "proposal_create_dispatch_attempted"; await context.persist();
  const created = await ports.governance("proposal_create", { kind: "persona_update", reason: "Synthetic isolated AI-name acceptance only.", basic_persona: basic });
  requireFact(created?.kind === "persona_update" && created.state === "pending" && typeof created.proposal_id === "string"
    && /^[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}$/.test(created.proposal_id) && /^[a-f0-9]{64}$/.test(created.candidate_sha256 ?? "")
    && created.base_revision === before.basic_persona_revision, "governed_persona_candidate_receipt_invalid");
  record.created_proposal = proposalReceipt(created); record.phase = "proposal_create_acknowledged"; await context.persist();
  const adopted = await ports.governance("credential_override_adopt", { voter_person_id: hint.actor_person_id, password, proposal_id: created.proposal_id });
  requireFact(adopted.proposal_id === created.proposal_id && adopted.candidate_sha256 === created.candidate_sha256, "governed_persona_adoption_binding_invalid");
  record.adoption_receipt = proposalReceipt(adopted); record.phase = "credential_override_result_observed"; await context.persist();
  const detail = await ports.governance("proposal_get", { proposal_id: created.proposal_id }, { readonly: true });
  record.proposal_readback = proposalReceipt(detail.proposal ?? {}); record.apply_failure_code = safeCode(detail.failure_code);
  const frozen = detail.candidate_content;
  requireFact(detail.proposal?.proposal_id === created.proposal_id && detail.proposal.candidate_sha256 === created.candidate_sha256
    && detail.proposal.state === "applied" && !detail.failure_code && frozen?.schema_version === "2.0"
    && frozen.appearance?.ai_name === aiName && (frozen.appearance.avatar_data_url ?? null) === basic.appearance.avatar_data_url
    && frozen.personality === basic.personality && Array.isArray(frozen.work_modes)
    && isDeepStrictEqual(modeMap(frozen.work_modes), modeMap(basic.work_modes))
    && isDeepStrictEqual(frozen.work_mode_selection, basic.work_mode_selection), "governed_persona_not_applied_or_frozen_candidate_changed");
  const after = await ports.front("/api/hub/settings?include_prompt_preview=false"); assertBasicPersona(after);
  requireFact(after.appearance.ai_name === aiName && (after.appearance.avatar_data_url ?? null) === basic.appearance.avatar_data_url
    && after.persona.personality === before.persona.personality && isDeepStrictEqual(modeMap(after.persona.work_modes), modeMap(before.persona.work_modes))
    && after.persona.active_work_modes?.[mode.scope_key] === mode.target_work_mode_id && after.basic_persona_revision !== before.basic_persona_revision,
  "governed_persona_field_readback_changed");
  const otherScopes = (value) => Object.fromEntries(Object.entries(value.persona.active_work_modes ?? {}).filter(([key]) => key !== mode.scope_key));
  const fixedTime = (value) => { const { now: _now, ...fixed } = value.time ?? {}; return fixed; };
  requireFact(isDeepStrictEqual(otherScopes(before), otherScopes(after)) && isDeepStrictEqual(fixedTime(before), fixedTime(after)), "unrelated_persona_scope_or_time_changed");
  record.after_revision = after.basic_persona_revision; record.phase = "governed_ai_name_read_back";
  record.personality_preserved = true; record.avatar_preserved = true; record.work_modes_preserved = true;
  record.other_work_mode_scopes_preserved = true; record.fixed_time_settings_preserved = true; record.direct_hub_settings_write_performed = false;
  return { proposal_id: created.proposal_id, proposal_state: detail.proposal.state, only_requested_change: "appearance.ai_name",
    all_other_governed_fields_preserved: true, before_revision: record.before_revision, after_revision: record.after_revision };
}

async function localFilesOwner(context, ports, record) {
  const deadline = Date.now() + LOCAL_FILES_LIMITS.observation_ms;
  const call = (name, command, payload, options = {}) => {
    requireFact(Date.now() < deadline, "local_files_observation_bound_exceeded");
    return ports.call(name, command, payload, { ...options, timeoutMs: Math.max(1, Math.min(options.timeoutMs ?? 10_000, deadline - Date.now())) });
  };
  const scopePorts = { call };
  await sameOwner(context, scopePorts);
  record.owner_scope_read_attempts = 1;
  const { paths } = context;
  const part = relative(join(workspace, ".validation"), resolve(paths.root));
  requireFact(context.report.kind === "isolated_live_acceptance_20261104" && context.report.initial_data_empty === true
    && part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`)
    && /^beichen-live-20261104-[a-z0-9-]{1,64}$/.test(basename(paths.root))
    && pathKey(paths.inputs) === pathKey(join(paths.root, "inputs")) && pathKey(paths.data) === pathKey(join(paths.root, "data")),
  "local_files_new_inputs_scope_required");
  for (const path of [join(workspace, ".validation"), paths.root, paths.inputs]) {
    const info = await lstat(path);
    requireFact(info.isDirectory() && !info.isSymbolicLink() && pathKey(await realpath(path)) === pathKey(path), "local_files_inputs_path_not_ordinary");
  }
  const location = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" }, { readonly: true, timeoutMs: 10_000 });
  requireFact(pathKey(location.data_root) === pathKey(paths.data) && pathKey(location.program_root) === pathKey(paths.installation),
    "local_files_native_data_binding_changed");
  record.limits = clone(LOCAL_FILES_LIMITS); record.native_file_effect_requests = 0; record.external_transfers = 0;
  record.route_scope = "I volume and only the known ancestors of this new inputs directory; no sibling directory opened or sibling name retained.";
  const { createNativeLocalFilesRuntime } = await (ports.loadLocalFiles ?? loadLocalFilesRuntime)();
  let nativeCalls = 0;
  const raw = (command, args) => {
    requireFact(Date.now() < deadline && nativeCalls++ < LOCAL_FILES_LIMITS.native_calls, "local_files_observation_bound_exceeded");
    record.native_calls = nativeCalls;
    return ports.localFiles(command, args, { timeoutMs: Math.max(1, Math.min(20_000, deadline - Date.now())) });
  };
  const runtime = createNativeLocalFilesRuntime(raw);
  requireFact(runtime.source === "native_owner", "local_files_native_owner_port_required");
  const directoryName = `lf-${nonce().slice(0, 8)}`, fileName = "ok.txt";
  const fixtureDirectory = join(paths.inputs, directoryName), fixtureFile = join(fixtureDirectory, fileName);
  const content = `ISOLATED_LOCAL_FILES_20261104_${nonce()}\n`;
  const volume = parse(fixtureDirectory).root;
  const route = relative(volume, fixtureDirectory).split(sep);
  requireFact(/^i:[\\/]$/i.test(volume) && route.every((name) => /^[A-Za-z0-9_.-]{1,96}$/.test(name) && ![".", ".."].includes(name)),
    "local_files_only_owned_i_route_allowed");
  record.fixture = { directory_name: directoryName, file_name: fileName, bytes: Buffer.byteLength(content), content_sha256: hash(content),
    create_new_attempts: 1, body_exported: false, removed_or_renamed: false };
  record.mutation_started = true; record.phase = "synthetic_fixture_create_new_attempted"; await context.persist();
  await mkdir(fixtureDirectory); await writeFile(fixtureFile, content, { flag: "wx" });
  for (const path of [fixtureDirectory, fixtureFile]) {
    const info = await lstat(path);
    requireFact(!info.isSymbolicLink() && pathKey(await realpath(path)) === pathKey(path)
      && (path === fixtureFile ? info.isFile() && info.nlink === 1 && info.size === Buffer.byteLength(content) : info.isDirectory()),
    "local_files_synthetic_fixture_changed");
  }
  record.phase = "synthetic_fixture_created"; await context.persist();
  const windowKey = `isolated-files-${nonce()}`;
  let view = await runtime.open(windowKey);
  record.owner_scope_read_attempts++; await sameOwner(context, scopePorts); record.owner_matches_after_open = true;
  record.open_generation = view.page_generation;
  view = await runtime.home(view); record.initial_home_generation = view.page_generation;
  const choices = await runtime.roots(view, null);
  requireFact(choices.after === null && choices.roots.length <= 64, "local_files_roots_unbounded");
  const roots = choices.roots.filter((root) => typeof root.selector === "string" && root.displayName.toLowerCase() === volume.toLowerCase() && root.kind === "logical_drive");
  requireFact(roots.length === 1 && ["unchecked", "available"].includes(roots[0].availability), "local_files_i_choice_unavailable_no_grant_override");
  record.roots = { count: choices.roots.length, selected_volume: "I:\\", selected_kind: roots[0].kind, selected_availability: roots[0].availability };
  let current = { view, directory: await runtime.enter(view, roots[0]) };
  requireFact(current.directory.kind === "directory" && current.directory.allowed_actions.includes("list"), "local_files_enter_not_listable");
  record.phase = "observed_i_choice_entered"; record.pages = []; record.navigation_generations = [];
  const find = async (name, kind, exactFixture = false) => {
    let cursor = null, revision = null; const seen = new Set();
    for (let pageIndex = 0; pageIndex < LOCAL_FILES_LIMITS.pages_per_directory; pageIndex++) {
      requireFact(record.pages.length < LOCAL_FILES_LIMITS.pages_total, "local_files_total_page_bound_exceeded");
      const page = await runtime.list(current.view, { directory_ref: current.directory.entry_ref, cursor, page_size: LOCAL_FILES_LIMITS.page_size });
      requireFact(revision === null || revision === page.revision, "local_files_listing_revision_changed_no_replay"); revision = page.revision;
      record.pages.push({ route_depth: record.navigation_generations.length, entries: page.entries.length, has_next: page.next_cursor !== null,
        revision_sha256: hash(page.revision) });
      const matches = page.entries.filter((entry) => entry.display_name === name);
      requireFact(matches.length <= 1 && (!exactFixture || page.next_cursor === null && page.entries.length === 1), "local_files_listing_target_ambiguous");
      if (matches.length === 1) {
        requireFact(matches[0].kind === kind && typeof matches[0].display_selector === "string", "local_files_target_kind_or_selector_invalid");
        return matches[0];
      }
      if (page.next_cursor === null) break;
      requireFact(!seen.has(page.next_cursor), "local_files_cursor_repeated_no_replay"); seen.add(page.next_cursor); cursor = page.next_cursor;
    }
    throw new Error("isolated_owner.local_files_target_not_in_bounded_metadata");
  };
  const qualify = async (entry) => {
    const rows = await runtime.qualify(current.view, [entry.display_selector]);
    requireFact(rows[0]?.status === "qualified", "local_files_qualification_denied_or_changed_no_override");
    requireFact(rows[0].entry.display_name === entry.display_name && rows[0].entry.kind === entry.kind,
      "local_files_qualification_target_changed");
    record.qualifications = (record.qualifications ?? 0) + 1;
    return rows[0].entry;
  };
  const adopt = (next, expectedName, operation) => {
    requireFact(next.directory.display_name === expectedName, "local_files_navigation_target_changed");
    record.navigation_generations.push({ operation, before: current.view.page_generation, after: next.view.page_generation });
    current = next;
  };
  for (const [index, name] of route.entries()) {
    const displayed = await find(name, "directory");
    if (index < route.length - 1) adopt(await runtime.navigateDisplay(current.view, displayed.display_selector), name, "navigate_display");
    else {
      const selected = await qualify(displayed);
      requireFact(selected.allowed_actions.includes("list"), "local_files_qualified_directory_not_listable");
      adopt(await runtime.navigate(current.view, selected.entry_ref), name, "navigate");
    }
  }
  const file = await qualify(await find(fileName, "file", true));
  requireFact(file.byte_length === Buffer.byteLength(content) && file.allowed_actions.includes("read_preview"), "local_files_synthetic_file_not_readable");
  const bytes = Buffer.from(await raw("local_files_read_preview", { view: current.view, entryRef: file.entry_ref,
    expectedRevision: file.revision, maxBytes: LOCAL_FILES_LIMITS.preview_bytes }));
  requireFact(bytes.equals(Buffer.from(content)), "local_files_synthetic_preview_changed");
  record.preview = { native_bytes: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex"), exact_synthetic_bytes: true, body_exported: false };
  adopt(await runtime.refresh(current.view), directoryName, "refresh");
  const refreshed = await find(fileName, "file", true);
  requireFact(refreshed.byte_length === bytes.length, "local_files_refresh_file_size_changed");
  adopt(await runtime.parent(current.view), basename(paths.inputs), "parent");
  const displayed = await find(directoryName, "directory");
  adopt(await runtime.navigateDisplay(current.view, displayed.display_selector), directoryName, "navigate_display");
  const finalFile = await qualify(await find(fileName, "file", true));
  requireFact(finalFile.byte_length === bytes.length && finalFile.allowed_actions.includes("read_preview"), "local_files_returned_file_changed");
  record.owner_scope_read_attempts++; await sameOwner(context, scopePorts); record.owner_matches_after_readback = true;
  const finalHome = await runtime.home(current.view); record.final_home_generation = finalHome.page_generation;
  await runtime.close(finalHome); await runtime.closeWindow(windowKey);
  record.browse_resources_closed = true; record.phase = "synthetic_native_browse_and_preview_read_back";
  record.authorization_changes = 0; record.unrelated_body_reads = 0; record.ancestor_metadata_only = true;
  return { native_owner_browse: true, exact_synthetic_preview: true, preview_bytes: bytes.length, fixture_directory: directoryName,
    native_calls: nativeCalls, pages: record.pages.length, logical_browse_resources_closed: true,
    whole_app_reopen_or_visual_ui_claimed: false, native_file_mutation_or_external_transfer_claimed: false };
}

export async function runOwnerStage(context, stage, ports) {
  requireFact(["notebook-owner", "active-note-restart", "persona-name", "local-files-owner"].includes(stage), "owner_stage_not_supported");
  const records = context.report.owner_acceptance ??= {};
  requireFact(stage !== "local-files-owner" || !records[stage]?.attempt_started, "local_files_stage_already_attempted_no_replay");
  requireFact(!records[stage]?.mutation_started, "owner_mutation_already_attempted_no_replay");
  const record = records[stage] = { status: "checking_preconditions", phase: "preconditions", started_at_utc: new Date().toISOString(), mutation_started: false,
    model_calls_dispatched: 0, automatic_mutation_retries: 0, ...(stage === "local-files-owner" ? { attempt_started: true } : {}) };
  await context.persist();
  try {
    const result = stage === "notebook-owner" ? await notebookOwner(context, ports, record)
      : stage === "active-note-restart" ? await activeNoteRestart(context, ports, record)
        : stage === "local-files-owner" ? await localFilesOwner(context, ports, record) : await personaName(context, ports, record);
    record.status = "passed"; return result;
  } catch (error) {
    record.status = context.unknown ? "HOLD" : "failed";
    record.failure_code = safeCode(error?.message) ?? safeCode(context.report.commands?.at(-1)?.code) ?? "isolated_owner.original_operation_or_contract_failed";
    if (record.mutation_started) { context.ownerHold = true; record.new_business_writes_held_for_review = true; context.report.status = "HOLD_owner_stage_requires_review"; }
    throw error;
  } finally { record.finished_at_utc = new Date().toISOString(); await context.persist(); }
}
