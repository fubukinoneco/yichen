import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createWriteStream } from "node:fs";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { createInterface } from "node:readline";
import { Writable } from "node:stream";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";
import * as native from "./native-session.mjs";
import { jsonRequest, waitForOwnerFrontend, waitForOwnerWorkbench } from "./internal-release-owner-readback.mjs";
import { invokeOwnerGovernance, invokeOwnerLocalFiles, runOwnerStage } from "./isolated-owner-stages-20261104.mjs";
import { BACKGROUND_ARGUMENTS, requireHiddenMainWindow } from "./native-background-window-20261104.mjs";
import { PRIVATE_VOICE_DESCRIPTION, runPrivateVoice, runPrivateVoiceReuse } from "./voice-live.mjs";
import { runOwnedReopen } from "./isolated-owned-reopen-20261105.mjs";
import { publishImage, readImageAfterReopen } from "./isolated-image-reopen.mjs";

export const KIND = "isolated_live_acceptance_20261104";
export const CHANNEL_ID = "volcengine_isolated_coding_20261104";
export const MODEL_ID = "ark-code-latest";
export const BASE_URL = "https://ark.cn-beijing.volces.com/api/coding/v3";
export const BUDGET = Object.freeze({ connection_probes: 1, initial_short_conversations: 1, additional_conversations: 5,
  initial_estimated_input_tokens: 100_000, initial_estimated_output_tokens: 8_000,
  estimate_is_provider_spending_cap: false, per_conversation_observation_ms: 180_000,
  note: "Conversation rounds are controlled by the unchanged product. Observe original usage; never infer a hard spend cap." });
const WORKSPACE = fileURLToPath(new URL("../../", import.meta.url));
const BRIDGE_CLIENT = join(WORKSPACE, "core/beichen_hub/tools/agent_control/bridge_client.py");
const AUDITOR = fileURLToPath(new URL("./isolated-prompt-audit-20261104.py", import.meta.url));
const runFile = promisify(execFile);
const hash = (value) => createHash("sha256").update(typeof value === "string" || Buffer.isBuffer(value) ? value : JSON.stringify(value)).digest("hex");
const nonce = () => randomBytes(12).toString("hex");
const need = (condition, code) => { if (!condition) throw new Error(`isolated_live.${code}`); };
const safeCode = (value) => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(value) ? value : null;
const safeFailure = (error) => safeCode(error?.message) ?? "isolated_live.contract_or_original_operation_failed";
const samePath = (left, right) => native.pathKey(left) === native.pathKey(right);
export const contained = (root, path) => {
  const part = relative(resolve(root), resolve(path));
  return !!part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`);
};

export function parseArguments(args) {
  if (args.length === 1 && args[0] === "--describe") return { describe: true };
  const values = new Map();
  for (let index = 0; index < args.length; index++) {
    const name = args[index];
    need(["--execute-live", "--preflight-only", "--executable", "--run-root", "--python", "--playwright"].includes(name)
      && !values.has(name), "argument_invalid");
    if (["--execute-live", "--preflight-only"].includes(name)) values.set(name, true);
    else { const value = args[++index]; need(typeof value === "string" && value && !value.startsWith("--"), "argument_value_required"); values.set(name, value); }
  }
  need(values.has("--execute-live") !== values.has("--preflight-only"), "explicit_mode_required");
  need(values.has("--executable") && values.has("--run-root") && values.has("--python"), "explicit_candidate_new_root_and_python_required");
  const executable = resolve(values.get("--executable")), root = resolve(values.get("--run-root"));
  need(basename(executable).toLowerCase() === "yichen.exe", "packaged_executable_required");
  need(["build", ".validation", "test_programs"].some((name) => contained(join(WORKSPACE, name), executable)), "candidate_outside_workspace_test_area");
  need(contained(join(WORKSPACE, ".validation"), root) && /^beichen-live-20261104-[a-z0-9-]{1,64}$/.test(basename(root)), "new_validation_root_required");
  need(!contained(dirname(executable), root) && !contained(root, executable), "evidence_and_program_must_be_separate");
  return { execute: values.has("--execute-live"), executable, root, installation: dirname(executable),
    python: resolve(values.get("--python")),
    playwright: values.get("--playwright") ?? process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright" };
}

export function description() {
  return { kind: KIND, paid_operations_automatic_on_start: 0, stages: ["inspect", "document-sync", "public-keys", "image-publish", "image-reopen", "image-read", "notebook-owner", "active-note-restart", "persona-name", "local-files-owner", "memory-source", "memory-source-followup", "memory-maintain", "memory-maintain-followup", "configure", "private-voice", "private-voice-reuse", "probe", "short", "task", "trace", "audit", "status", "exit"],
    configure_input: { stage: "configure", api_key: "<stdin-only; not saved>" },
    task_input: { stage: "task", name: "<unique-label>", prompt_file: "<new-run-root>/inputs/<synthetic-prompt>.txt" },
    task_rules: "Only deliberately prepared synthetic input under this new run root; each command is one separate paid approval.",
    private_voice: PRIVATE_VOICE_DESCRIPTION,
    channel_id: CHANNEL_ID, model_id: MODEL_ID, base_url: BASE_URL, budget: BUDGET,
    restrictions: ["No auth bypass, old data, network-mode changes, provider retries, forced process termination or credential copies.",
      "Unknown submissions hold new writes. Original read-only diagnosis and explicit normal exit remain available.",
      "No finally-driven App exit: the owned process remains for separately approved stages until explicit exit."] };
}

// Keep an uncommitted suffix so a secret split across arbitrary stream chunks is never written first.
export function redactChunk(pending, incoming, secrets, final = false) {
  const data = Buffer.concat([pending, Buffer.from(incoming)]);
  const keys = [...secrets].filter(Boolean).map((value) => Buffer.from(value));
  const limit = final ? data.length : Math.max(0, data.length - Math.max(1, ...keys.map((key) => key.length)) + 1);
  const output = []; let cursor = 0;
  while (cursor < limit) {
    let found = -1, selected;
    for (const key of keys) { const index = data.indexOf(key, cursor); if (index >= 0 && (found < 0 || index < found || index === found && key.length > selected.length)) { found = index; selected = key; } }
    if (found < 0 || found >= limit) break;
    output.push(data.subarray(cursor, found), Buffer.from("[REDACTED]")); cursor = found + selected.length;
  }
  if (cursor < limit) { output.push(data.subarray(cursor, limit)); cursor = limit; }
  return { output: Buffer.concat(output), pending: data.subarray(cursor) };
}

export function redactingWriter(path, options, secrets, createTarget = createWriteStream) {
  const target = createTarget(path, options); let pending = Buffer.alloc(0); let targetClosed = false;
  const writer = new Writable({
    write(chunk, _encoding, done) {
      const result = redactChunk(pending, chunk, secrets); pending = result.pending;
      if (result.output.length) target.write(result.output, done); else done();
    },
    final(done) {
      const result = redactChunk(pending, Buffer.alloc(0), secrets, true); pending = Buffer.alloc(0);
      target.once("finish", done); target.end(result.output);
    },
    destroy(error, done) {
      if (targetClosed) return done(error);
      target.once("close", () => done(error));
      if (!target.destroyed) target.destroy(error);
    },
  });
  target.once("close", () => { targetClosed = true; });
  target.once("error", (error) => writer.destroy(error));
  return writer;
}

export function channelDraft() {
  return { channel_id: CHANNEL_ID, provider_id: "volcengine", adapter: "openai", channel_role: "chat", system_managed: false,
    enabled: true, native_web_search_enabled: false, base_url: BASE_URL, auth_kind: "bearer", max_concurrent: 1, headers: {},
    models: [{ model_id: MODEL_ID, provider_model: MODEL_ID, operations: ["chat"], capabilities: ["tool_calling", "structured_output"], default_parameters: {} }],
    options: { api_variant: "openai_chat_completions" } };
}

export function providerSummary(value) {
  need(value?.schema_version === "2.0" && Number.isSafeInteger(value.catalog_revision) && Array.isArray(value.channels), "provider_snapshot_shape_invalid");
  return { schema_version: "2.0", catalog_revision: value.catalog_revision, catalog_sha256: value.catalog_sha256,
    channels: value.channels.map((row) => ({ channel_id: row.channel?.channel_id, adapter: row.channel?.adapter,
      enabled: row.channel?.enabled, model_ids: row.channel?.models?.map((item) => item.model_id),
      credential_present: row.credential?.credential_present === true, credential_generation: row.credential?.generation ?? null,
      routable: row.routable, unavailable_reason: safeCode(row.unavailable_reason) })) };
}

export function voiceCatalogFacts(channels) {
  const matches = channels.filter((row) => row.channel_id === "gpt_sovits_minimal");
  need(matches.length <= 1, "voice_channel_ambiguous");
  const voices = matches[0]?.local_voice_catalog;
  if (!Array.isArray(voices)) return { status: "not_exposed", inference_tested: false };
  need(voices.every((row) => row && typeof row.voice_id === "string"), "voice_catalog_shape_invalid");
  return { status: "observed", voice_count: voices.length,
    official_base_present: voices.some((row) => row.voice_id === "official-base"),
    licenses_entry_present: voices.some((row) => row.voice_id === "licenses"), inference_tested: false };
}

function scrub(value, secrets) {
  if (typeof value === "string") { let result = value; for (const secret of secrets) result = result.replaceAll(secret, "[REDACTED]"); return result; }
  if (Array.isArray(value)) return value.map((item) => scrub(item, secrets));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value)
    .filter(([key]) => !/^(api_key|credential_value|password|passphrase|token|authorization|masked_tail)$/i.test(key))
    .map(([key, item]) => [key, scrub(item, secrets)]));
  return value;
}

function metadata(value, depth = 0) {
  if (depth > 8) return "[depth omitted]";
  if (typeof value === "number" || typeof value === "boolean" || value === null) return value;
  if (typeof value === "string") return /^[A-Za-z0-9_][A-Za-z0-9_.:/ -]{0,159}$/.test(value) ? value : { omitted_text_sha256: hash(value), characters: value.length };
  if (Array.isArray(value)) return value.slice(0, 256).map((item) => metadata(item, depth + 1));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).slice(0, 256)
    .filter(([key]) => !/api_key|credential|password|passphrase|token|authorization|content|prompt|text|headers|options|payload|url/i.test(key))
    .map(([key, item]) => [key, metadata(item, depth + 1)]));
  return null;
}

async function ordinary(path, kind) {
  const info = await lstat(path); need(!info.isSymbolicLink() && (kind === "file" ? info.isFile() : info.isDirectory()), "ordinary_path_required");
  need(samePath(path, await realpath(path)), "reparse_or_aliased_path_refused"); return info;
}

export function ownedEnvironment(paths, port, parent = process.env) {
  const env = native.nativeEnvironment(paths.data, paths.profile, port);
  for (const key of Object.keys(env)) delete env[key];
  for (const key of ["SystemRoot", "WINDIR", "PATH", "PATHEXT", "COMSPEC", "LOCALAPPDATA", "APPDATA", "USERPROFILE", "PROGRAMDATA", "HOMEDRIVE", "HOMEPATH", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE"]) {
    const found = Object.keys(parent).find((name) => name.toLowerCase() === key.toLowerCase()); if (found) env[found] = parent[found];
  }
  return { ...env, TEMP: paths.temp, TMP: paths.temp, YICHEN_DATA_ROOT: paths.data, WEBVIEW2_USER_DATA_FOLDER: paths.profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1` };
}

async function preflight(options) {
  await ordinary(options.installation, "directory"); await ordinary(options.executable, "file");
  need(!(await native.exists(options.root)), "run_root_already_exists_no_reuse");
  await ordinary(dirname(options.root), "directory");
  for (const file of ["runtime/beichen-sidecar/beichen-sidecar.exe", "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/postgresql/bin/postgres.exe"]) await ordinary(join(options.installation, file), "file");
  await ordinary(resolve(options.python), "file");
  process.env.YICHEN_PLAYWRIGHT_PACKAGE = options.playwright; native.assertNativePrerequisites();
  return { candidate_paths_present: true, new_run_root_absent: true, prerequisite_checked_without_app_or_model_start: true };
}

async function start(options) {
  const preflightFacts = await preflight(options);
  const paths = { root: options.root, installation: options.installation, data: join(options.root, "data"), profile: join(options.root, "webview"), temp: join(options.root, "temp"), inputs: join(options.root, "inputs") };
  await mkdir(paths.root); for (const path of [paths.data, paths.profile, paths.temp, paths.inputs]) await mkdir(path);
  const secrets = new Set(), report = { schema_version: 1, kind: KIND, status: "starting", started_at_utc: new Date().toISOString(), paths,
    executable: options.executable, preflight: preflightFacts, initial_data_empty: true, budget: BUDGET, commands: [], bridge_commands: [], stages: [], tasks: [],
    restrictions: { old_user_data_read: false, auth_bypass: false, network_settings_changed: false, forced_termination: false, provider_retries: false, secret_copies_written: false },
    gaps: ["Persona/avatar crop/save/cancel UI was already accepted by the user and is not repeated by this harness; owner reads do not substitute for UI evidence.",
      "Owner-native synthetic artifact creation is not by itself proof of visual rendering or media playback."] };
  let saving = Promise.resolve();
  const persist = () => { const encoded = JSON.stringify(scrub(report, secrets), null, 2) + "\n"; saving = saving.then(() => writeFile(join(paths.root, "report.json"), encoded)); return saving; };
  const context = { options, paths, secrets, report, persist, peer: null, unknown: false, paidHold: false, configured: false, configureAttempted: false, probeAttempted: false, shortAttempted: false, additional: 0, closed: false };
  await persist();
  report.cdp_port = await native.availablePort();
  // startOwned's fixed writer would persist raw bytes. Use its exact owned-child observer with a pre-write redactor.
  report.launch_arguments = [...BACKGROUND_ARGUMENTS];
  const child = spawn(options.executable, [...BACKGROUND_ARGUMENTS], { cwd: paths.installation, env: ownedEnvironment(paths, report.cdp_port), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  context.owned = native.observeOwnedChild(child, options.executable, paths.root, "app", {
    createWriter: (path, writerOptions) => redactingWriter(path, writerOptions, secrets),
  });
  report.process = context.owned.row; await persist();
  context.call = async (name, command, payload = {}, { readonly = false, timeoutMs = 180_000 } = {}) => {
    need(!context.closed && ((!context.unknown && !context.ownerHold) || readonly), "unknown_or_held_original_submission_blocks_new_writes");
    try { return await native.invoke(context.peer, name, command, payload, { timeoutMs }); }
    catch (error) { if (error.semantic !== true) { context.unknown = true; report.status = "HOLD"; } throw error; }
    finally { await persist(); }
  };
  try {
    context.peer = await native.connectNative(report.cdp_port, report, context.owned, "http://tauri.localhost/");
    context.peer.persistObservation = persist;
    await checkBackgroundMainWindow(context, "cdp_ready");
    const before = await context.call("identity_auth_status", "identity.auth_status", {}, { readonly: true });
    need(before.phase === "locked" && before.setup_state === "first_registration_required" && before.identity_count === 0, "fresh_unregistered_data_required");
    const passphrase = `Synthetic-${nonce()}`; secrets.add(passphrase);
    Object.defineProperty(context, "privateAuth", { value: { passphrase, accountName: "isolated-20261104" }, enumerable: false });
    await context.call("identity_create", "identity.create", { account_name: "isolated-20261104", display_name: "Isolated acceptance", device_name: "Isolated 20261104", passphrase });
    const authenticated = await context.call("identity_confirm_backup", "identity.confirm_backup");
    await checkBackgroundMainWindow(context, "identity_confirmed");
    const identity = authenticated.status;
    need(identity.phase === "authenticated" && identity.session_kind === "formal_device" && /^[a-f0-9]{64}$/.test(identity.person_id ?? "")
      && /^[a-f0-9]{32}$/.test(identity.personal_workspace_id ?? ""), "normal_owner_authentication_required");
    report.identity = { person_id: identity.person_id, device_id: identity.device_id, personal_workspace_id: identity.personal_workspace_id, session_kind: identity.session_kind };
    const location = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" }, { readonly: true });
    need(samePath(location.data_root, paths.data) && samePath(location.program_root, paths.installation), "native_root_binding_mismatch");
    report.native_location = { data_root: location.data_root, program_root: location.program_root, installation_root: location.installation_root, build_id: location.release?.build_id ?? null };
    report.status = "authenticated_ready"; await persist();
  } catch (error) { report.failure = safeFailure(error); context.ownerHold = true;
    report.status = context.closed ? "naturally_exited_with_hold" : "HOLD"; await persist(); }
  return context;
}

export async function checkBackgroundMainWindow(context, phase, { nativeApi = native } = {}) {
  try {
    return await requireHiddenMainWindow(context.peer, context.report, phase, { persist: context.persist,
      onVisible: async () => { context.ownerHold = true; await exit(context, nativeApi); } });
  } catch (error) { context.ownerHold = true; throw error; }
}

async function front(context, path, body) {
  const reads = ["/api/settings", "/api/llm/channels", "/api/hub/settings?include_prompt_preview=false", "/api/module01/settings", "/api/sequence", "/api/health", "/api/framework/settings", "/api/trace?limit=500"];
  need((body === undefined ? reads : ["/api/llm/channels", "/api/settings", "/api/framework/settings"]).includes(path), "owner_frontend_route_not_allowlisted");
  need(body === undefined || !context.unknown && !context.ownerHold, "unknown_or_held_original_submission_blocks_new_writes");
  const call = (name, command, payload) => context.call(name, command, payload, { readonly: true });
  const info = await waitForOwnerFrontend({ call, report: context.report });
  const url = new URL(info.url), token = new URLSearchParams(url.hash.slice(1)).get("access_token");
  need(url.protocol === "http:" && url.hostname === "127.0.0.1" && !url.username && !url.password && /^[a-f0-9]{64}$/.test(token ?? ""), "owner_frontend_grant_invalid");
  context.secrets.add(token);
  try { return await jsonRequest(new URL(path, url.origin), { method: body === undefined ? "GET" : "POST", headers: { "X-Yichen-Embed-Token": token }, body, journal: context.report.owner_http_commands ??= [] }); }
  catch (error) { if (!error.httpObservation && error.message === "owner_readback.transport_unknown_no_replay") { context.unknown = true; context.report.status = "HOLD"; } throw error; }
  finally { await context.persist(); }
}

async function bridge(context, operation, argumentsList = [], { readonly = false } = {}) {
  need(!context.closed && ((!context.unknown && !context.ownerHold) || readonly), "unknown_or_held_original_submission_blocks_new_writes");
  const row = { operation, started_at_utc: new Date().toISOString(), outcome: "unknown" }; context.report.bridge_commands.push(row); await context.persist();
  let stdout;
  try {
    const endpoint = JSON.parse(await readFile(join(context.paths.data, "system/agent-bridge/endpoint.json"), "utf8"));
    need(/^[a-f0-9]{64}$/.test(endpoint.token ?? ""), "owned_bridge_grant_invalid"); context.secrets.add(endpoint.token);
    try { ({ stdout } = await runFile(context.options.python, [BRIDGE_CLIENT, "--endpoint-file", join(context.paths.data, "system/agent-bridge/endpoint.json"), operation, ...argumentsList],
      { windowsHide: true, timeout: 45_000, maxBuffer: 5 * 1024 * 1024, env: { ...process.env, PYTHONIOENCODING: "utf-8" } })); }
    catch (error) { if (typeof error.stdout === "string") stdout = error.stdout; else throw error; }
    const result = JSON.parse(stdout.replace(/^\uFEFF/, ""));
    if (result.ok !== true) {
      row.code = safeCode(result.error?.code) ?? "agent.client_failed";
      row.diagnostic = metadata(result.error?.diagnostic);
      row.outcome = result.error?.diagnostic?.stage === "server_rejection" ? "rejected" : "unknown";
      if (row.outcome === "unknown") context.unknown = true;
      throw new Error(row.code);
    }
    row.outcome = "succeeded"; return result.data;
  } catch (error) { if (row.outcome === "unknown") { context.unknown = true; context.report.status = "HOLD"; } throw error; }
  finally { row.finished_at_utc = new Date().toISOString(); await context.persist(); }
}

async function inspect(context) {
  need(context.report.identity, "normal_owner_identity_required");
  const snapshot = await waitForOwnerWorkbench({ call: (name, command, payload) => context.call(name, command, payload, { readonly: true }), report: context.report });
  // The reused readiness helper returns an already scrubbed keyed catalog, not its raw provider response.
  const provider = { schema_version: snapshot.schema_version, catalog_revision: snapshot.catalog_revision, channel_count: Object.keys(snapshot.channels).length,
    channels: Object.values(snapshot.channels).map((row) => ({ channel_id: row.channel.channel_id, adapter: row.channel.adapter, enabled: row.channel.enabled,
      model_ids: row.channel.models.map((model) => model.model_id), credential_present: row.credential?.credential_present === true })) };
  const settings = await front(context, "/api/settings"), channels = await front(context, "/api/llm/channels");
  const persona = await front(context, "/api/hub/settings?include_prompt_preview=false"), module01 = await front(context, "/api/module01/settings");
  const observed = { observed_at_utc: new Date().toISOString(), workbench: provider,
    voice_catalog: voiceCatalogFacts(channels.channels),
    beichen_channels: channels.channels.map((channel) => ({ channel_id: channel.channel_id, adapter: channel.adapter, enabled: channel.enabled,
      api_key_configured: channel.api_key_configured === true || channel.api_key_present === true, model_ids: channel.models?.map((model) => model.model_id) })),
    roles: metadata(settings.roles), role_status: metadata(await context.call("beichen_llm_role_status", "beichen.llm_role_status", {}, { readonly: true })),
    persona: { basic_persona_revision: persona.basic_persona_revision, personality_sha256: hash(persona.persona?.personality ?? ""), appearance_sha256: hash(persona.appearance ?? null),
      work_mode_count: persona.persona?.work_modes?.length ?? null, avatar_present: !!persona.appearance?.avatar_data_url, cancellation_observed: false },
    personality_model: metadata(module01.personality_model), tools: metadata(await bridge(context, "capability-registry-diagnostics", [], { readonly: true })),
    organizer: metadata(await bridge(context, "xingshi-organizer-schedule-status", [], { readonly: true })),
    runtime: metadata(await bridge(context, "beichen-runtime-status", [], { readonly: true })), tables: [] };
  for (const dataset of ["formal_memory", "event_records", "cognition_records", "temporary_knowledge", "relationship_records", "social_organizations", "weekly_journals", "monthly_journals", "yearly_journals"]) {
    const result = await context.call("xingshi_formal_business_query", "xingshi.formal.business.query", { dataset, query_text: null, limit: 1, offset: 0, max_output_bytes: 4096 }, { readonly: true });
    observed.tables.push({ dataset, observed_rows: result.records?.length ?? null, truncated: result.truncated, next_offset: result.next_offset, public_listing_only: true });
  }
  context.report.inspections ??= []; context.report.inspections.push(observed); return { observed: "settings_roles_persona_tools_tables_organizer", workbench_channel_count: provider.channel_count };
}

async function documentSync(context) {
  need(!context.closed && !context.unknown && !context.ownerHold && context.report.identity && !context.documentSyncAttempted,
    "document_sync_not_safe_or_already_attempted");
  need(context.report.tasks.every(task => task.stage === "terminal_acknowledged" && task.acknowledged === true),
    "unsettled_conversation_blocks_document_sync");
  context.documentSyncAttempted = true;
  const record = context.report.document_sync = { phase: "checking_identity", reload_attempted: false, app_restarts: 0, identity_mutations: 0,
    visual_render_claimed: false };
  const check = async () => {
    const auth = await context.call("identity_auth_status", "identity.auth_status", {}, { readonly: true, timeoutMs: 10_000 });
    need(auth.phase === "authenticated" && ["person_id", "device_id", "personal_workspace_id", "session_kind"]
      .every(key => auth[key] === context.report.identity[key]), "document_sync_owner_changed");
    need(!context.owned.row.exit && !context.peer.exitRequested, "document_sync_original_process_ended");
  };
  await check();
  record.reload_attempted = true; record.phase = "document_reload_dispatched"; await context.persist();
  await context.peer.page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 });
  await context.peer.page.getByRole("navigation", { name: "当前工作区工具栏", exact: true }).waitFor({ state: "attached", timeout: 90_000 });
  await check();
  record.phase = "original_identity_desktop_attached"; await context.persist();
  return record;
}

async function publicKeys(context) {
  need(!context.closed && context.report.identity && !context.publicKeysAttempted, "public_keys_not_safe_or_already_attempted");
  context.publicKeysAttempted = true;
  const record = context.report.public_credential_refs = { kind: "isolated_public_credential_ownership", complete: false, entries: [],
    credential_values_read: false, business_writes_dispatched: 0, binding: { ...context.report.identity, data_root: context.paths.data } };
  const auth = await context.call("identity_auth_status", "identity.auth_status", {}, { readonly: true, timeoutMs: 10_000 });
  need(auth.phase === "authenticated" && ["person_id", "device_id", "personal_workspace_id", "session_kind"]
    .every(key => auth[key] === context.report.identity[key]), "public_keys_owner_changed");
  const location = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" }, { readonly: true });
  need(samePath(location.data_root, context.paths.data) && samePath(location.program_root, context.paths.installation), "public_keys_root_changed");
  const seen = new Set(); let offset = 0, total = null;
  for (let pageIndex = 0; pageIndex < 10; pageIndex++) {
    const page = await invokeOwnerGovernance(context, "settings_page", { dataset: "external_core_admins", limit: 100, offset }, { readonly: true });
    need(Array.isArray(page?.records) && page.records.length <= 100 && Number.isSafeInteger(page.total)
      && page.total >= 0 && page.total <= 1000 && page.offset === offset, "public_keys_page_invalid");
    need(total === null || page.total === total, "public_keys_page_total_changed"); total = page.total;
    for (const row of page.records) {
      if (row.credential_record_id === null || row.credential_record_id === undefined) continue;
      need(/^gcred[a-f0-9]{32}$/.test(row.credential_record_id) && Number.isSafeInteger(row.credential_revision) && row.credential_revision > 0,
        "public_keys_reference_invalid");
      const ref = `beichengovernance.${row.credential_record_id}.${row.credential_revision}`;
      if (!seen.has(ref)) {
        seen.add(ref);
        record.entries.push({ credential_record_id: row.credential_record_id, credential_revision: row.credential_revision,
          protected_secret_ref: ref, identity_person_id: row.identity_person_id, person_id: row.person_id,
          status: safeCode(row.status), credential_state: safeCode(row.credential_state) });
      }
    }
    offset += page.records.length;
    need(offset <= page.total, "public_keys_page_total_changed");
    if (offset === page.total) { record.complete = true; break; }
    need(page.records.length > 0, "public_keys_page_did_not_advance");
  }
  need(record.complete, "public_keys_page_bound_exhausted");
  await context.persist();
  return { complete: true, references: record.entries.length, credential_values_read: false };
}

async function configure(context, command) {
  need(!context.unknown && !context.ownerHold && !context.configureAttempted && context.report.identity, "configure_not_safe_or_already_attempted");
  const apiKey = command.api_key; need(typeof apiKey === "string" && /^[\x21-\x7e]{8,8192}$/.test(apiKey), "stdin_api_key_invalid");
  context.secrets.add(apiKey);
  const snapshot = await context.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}, { readonly: true });
  providerSummary(snapshot); need(!snapshot.channels.some((row) => row.channel?.channel_id === CHANNEL_ID), "isolated_channel_already_exists_no_overwrite");
  const existing = await front(context, "/api/llm/channels"); need(!existing.channels.some((row) => row.channel_id === CHANNEL_ID), "beichen_channel_already_exists_no_overwrite");
  context.configureAttempted = true;
  const channel = channelDraft();
  const applied = await context.call("llm_workbench_provider_management_apply", "llm.management.providers.apply", {
    expected_revision: snapshot.catalog_revision, caller_idempotency_key: `isolated-channel-${nonce()}`,
    mutation: { mutation_kind: "put_channel", channel, credential_action: "set", expected_credential_generation: 0, credential_value: apiKey } });
  need(applied.catalog?.disposition === "applied" && applied.runtime?.state === "applied", "workbench_channel_apply_not_confirmed");
  const control = await context.call("llm_workbench_control_snapshot", "llm.control.snapshot", {}, { readonly: true });
  const modelRef = "model:managed." + hash([CHANNEL_ID, MODEL_ID]).slice(0, 48);
  need(control.schema_version === "2.0" && control.model_options?.options?.some((row) => row.model_option_ref === modelRef && row.selectable), "exact_standard_workbench_model_option_missing");
  const defaults = { chat: modelRef, vision: null, embedding: null, rerank: null, image_generation: null, video_generation: null, speech_to_text: null, text_to_speech: null };
  const selected = await context.call("llm_workbench_control_apply", "llm.control.apply", { expected_settings_revision: control.settings.settings_revision,
    patch: { default_main_model_ref: modelRef, role_default_model_refs: defaults, active_main_slots: 1, child_slots_per_main: 1 } });
  need(["applied", "no-change"].includes(selected.disposition), "workbench_standard_selection_not_confirmed");
  const { system_managed: _system, native_web_search_enabled: _web, ...beichenChannel } = channel;
  await front(context, "/api/llm/channels", { ...beichenChannel, api_key: apiKey });
  const beichenSettings = await front(context, "/api/settings", { roles: { primary_chat: { enabled: true, channel_id: CHANNEL_ID, model_id: MODEL_ID } } });
  need(beichenSettings.roles?.primary_chat?.channel_id === CHANNEL_ID && beichenSettings.roles.primary_chat.model_id === MODEL_ID, "beichen_owner_route_not_confirmed");
  const readback = await context.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}, { readonly: true });
  const row = readback.channels.find((entry) => entry.channel?.channel_id === CHANNEL_ID);
  need(row?.credential?.credential_present === true && row.channel.base_url === BASE_URL && row.channel.enabled === true
    && row.channel.models.some((model) => model.model_id === MODEL_ID && model.provider_model === MODEL_ID)
    && row.channel.options?.api_variant === "openai_chat_completions", "standard_coding_route_readback_not_confirmed");
  const beichenReadback = await front(context, "/api/llm/channels");
  const beichenRoute = beichenReadback.channels.find((entry) => entry.channel_id === CHANNEL_ID);
  need(beichenRoute?.base_url === BASE_URL && beichenRoute.enabled === true
    && beichenRoute.models.some((model) => model.model_id === MODEL_ID && model.provider_model === MODEL_ID), "beichen_coding_route_readback_not_confirmed");
  context.configured = true; context.report.configuration = { channel_id: CHANNEL_ID, model_id: MODEL_ID, base_url: BASE_URL, adapter: "openai",
    workbench_model_option_ref: modelRef, workbench: providerSummary(readback), beichen_owner_route: { channel_id: CHANNEL_ID, model_id: MODEL_ID },
    credential_supplied_through_stdin_only: true, ordinary_credential_copy_written: false, provider_calls_for_configuration: 0 };
  return { configured: true, provider_calls_dispatched_by_stage: 0 };
}

async function probe(context) {
  need(context.configured && !context.unknown && !context.ownerHold && !context.paidHold && !context.probeAttempted, "probe_not_safe_or_already_attempted"); context.probeAttempted = true;
  context.report.probe = { stage: "dispatch_attempted", channel_id: CHANNEL_ID, model_id: MODEL_ID }; await context.persist();
  const result = await context.call("llm_workbench_provider_management_test", "llm.management.providers.test", { channel_id: CHANNEL_ID, model_id: MODEL_ID });
  context.report.probe = { stage: "original_result_observed", status: result.status, code: safeCode(result.code), operation: result.operation, elapsed_ms: result.elapsed_ms };
  if (result.status !== "success") { context.paidHold = true; throw new Error("isolated_live.connection_probe_not_successful_no_retry"); }
  return context.report.probe;
}

async function observeTerminal(context, task) {
  const deadline = Date.now() + BUDGET.per_conversation_observation_ms;
  for (let attempt = 0; Date.now() < deadline; attempt++) {
    const result = await bridge(context, "beichen-conversation-terminal-pull", ["--request-id", task.request_id], { readonly: true });
    const delivery = result?.delivery;
    if (delivery) {
      need(delivery.delivery_id === task.request_id && delivery.session_id === task.session_id && Array.isArray(delivery.updates)
        && hash(delivery.user_text) === task.input_sha256
        && delivery.updates.every((update) => update.request_id === task.request_id), "original_terminal_binding_invalid");
      const terminal = delivery.updates.at(-1); need(["completed", "failed", "cancelled", "interaction"].includes(terminal?.kind), "original_terminal_kind_invalid");
      task.terminal = terminal.kind; task.terminal_code = safeCode(terminal.code); task.terminal_observed_at_utc = new Date().toISOString();
      task.update_kinds = delivery.updates.map((update) => update.kind);
      const output = delivery.updates.filter((update) => ["delta", "completed"].includes(update.kind) && typeof update.text === "string").map((update) => update.text).join("");
      task.output_text_characters = output.length; task.output_text_sha256 = hash(output);
      task.returned_attachment_count = delivery.updates.filter((update) => update.kind === "attachment").length;
      await context.persist();
      const ack = await bridge(context, "beichen-conversation-terminal-ack", ["--delivery-id", task.request_id]); need(ack?.acknowledged === true, "terminal_ack_not_confirmed");
      task.acknowledged = true; task.stage = "terminal_acknowledged";
      if (terminal.kind !== "completed") context.paidHold = true;
      return;
    }
    await native.delay(Math.min(1000 * (attempt + 1), 5000));
  }
  task.stage = "terminal_deadline_unknown"; context.unknown = true; context.report.status = "HOLD";
  throw new Error("isolated_live.original_conversation_outcome_unknown_no_replay");
}

async function conversation(context, command, short) {
  need(context.configured && context.report.probe?.status === "success" && !context.unknown && !context.ownerHold && !context.paidHold, "paid_stage_precondition_failed");
  const name = short ? "initial-short" : command.name;
  need(typeof name === "string" && /^[a-z][a-z0-9-]{0,47}$/.test(name) && !context.report.tasks.some((row) => row.name === name), "unique_synthetic_task_label_required");
  let text, inputPath;
  if (short) { need(!context.shortAttempted, "short_conversation_already_attempted"); text = "\u8fd9\u662f\u65b0\u5efa\u72ec\u7acb\u6d4b\u8bd5\u8eab\u4efd\u7684\u5408\u6210\u9a8c\u6536\u5bf9\u8bdd\u3002\u8bf7\u53ea\u7528\u4e00\u53e5\u7b80\u77ed\u4e2d\u6587\u786e\u8ba4\u5df2\u6536\u5230\uff0c\u4e0d\u4f7f\u7528\u5de5\u5177\uff0c\u4e0d\u641c\u7d22\u6216\u8bfb\u5199\u6587\u4ef6\u3002"; }
  else {
    need(context.shortAttempted && context.report.tasks.find((row) => row.name === "initial-short")?.terminal === "completed"
      && context.additional < BUDGET.additional_conversations && typeof command.prompt_file === "string", "later_task_requires_completed_short_and_separate_approval");
    inputPath = resolve(command.prompt_file); need(contained(context.paths.inputs, inputPath), "synthetic_prompt_must_be_inside_new_inputs");
    const info = await ordinary(inputPath, "file"); need(info.size > 0 && info.size <= 16_384, "synthetic_prompt_size_invalid"); text = await readFile(inputPath, "utf8");
  }
  need(![...context.secrets].some((secret) => text.includes(secret)), "credential_in_synthetic_prompt_refused");
  if (short) context.shortAttempted = true; else context.additional++;
  const task = { name, request_id: `conversation-isolated-20261104-${nonce()}`, session_id: "desktop-conversation", started_at_utc: new Date().toISOString(),
    input_sha256: hash(text), input_bytes: Buffer.byteLength(text), stage: "send_dispatch_attempted" };
  context.report.tasks.push(task);
  inputPath ??= join(context.paths.inputs, `${name}.txt`);
  if (short) await writeFile(inputPath, text, { flag: "wx" });
  context.inputTexts ??= new Map(); context.inputTexts.set(task.request_id, text); await context.persist();
  const accepted = await bridge(context, "beichen-conversation-send", ["--request-id", task.request_id, "--session-id", task.session_id, "--text-file", inputPath]);
  need(accepted?.request_id === task.request_id, "conversation_acceptance_binding_invalid"); task.stage = "accepted"; await context.persist();
  try { await observeTerminal(context, task); }
  catch (error) { context.paidHold = true; if (task.stage === "accepted") { context.unknown = true; context.report.status = "HOLD"; } throw error; }
  if (short && task.terminal === "completed" && task.output_text_characters === 0) {
    context.paidHold = true; throw new Error("isolated_live.short_completed_without_nonempty_reply");
  }
  return { name, request_id: task.request_id, terminal: task.terminal, acknowledged: task.acknowledged === true };
}

export function originalTracePage(result, category, runId) {
  const page = result?.page;
  need(result?.schema_version === 1 && result.lookup_status === "found" && result.category === category
    && result.flow === "message" && result.run_id === runId && page?.category === category
    && page.private_payloads === "not_exported" && Array.isArray(page.records)
    && (page.next_cursor === null || typeof page.next_cursor === "string") && page.coverage,
  "trace_metadata_contract_invalid");
  return page;
}

async function trace(context, command) {
  const task = context.report.tasks.find((row) => row.request_id === command.request_id) ?? (command.request_id ? null : context.report.tasks.at(-1));
  need(task, "own_original_request_required");
  const diagnostics = await bridge(context, "beichen-conversation-diagnostics", ["--request-id", task.request_id, "--flow", "message"], { readonly: true });
  task.diagnostics = metadata(diagnostics);
  if (typeof diagnostics.run_id === "string" && /^[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}$/.test(diagnostics.run_id)) task.run_id = diagnostics.run_id;
  task.trace ??= {};
  for (const category of ["tools", "model", "prompts"]) {
    if (task.trace[category]?.coverage?.complete === true) continue;
    const pages = []; let cursor = null;
    for (let page = 0; page < 16; page++) {
      const result = await bridge(context, "beichen-conversation-trace", ["--request-id", task.request_id, "--flow", "message", "--category", category, ...(cursor ? ["--cursor", cursor] : [])], { readonly: true });
      const { next_cursor: next, ...safe } = originalTracePage(result, category, task.run_id);
      pages.push(safe); cursor = next;
      if (!cursor) break;
    }
    task.trace[category] = { pages, coverage: pages.at(-1)?.coverage ?? null, page_bound_exhausted: !!cursor };
  }
  return { request_id: task.request_id, run_id: task.run_id ?? null, categories: Object.fromEntries(Object.entries(task.trace).map(([name, value]) => [name, value.coverage])) };
}

async function audit(context, command) {
  const task = context.report.tasks.find((row) => row.request_id === command.request_id) ?? (command.request_id ? null : context.report.tasks.at(-1));
  need(task && task.run_id, "read_original_trace_before_prompt_audit");
  const projections = [];
  for (const section of ["personality", "tool_navigation", "notebook"]) {
    const result = await context.call("xingshi_formal_prompt_read", "xingshi.formal.prompt.read", { section, source: "latest" }, { readonly: true });
    projections.push({ section, state: result.state, snapshot_id: result.snapshot_id, content_sha256: hash(result.content ?? ""), characters: result.content?.length ?? 0 });
  }
  task.native_prompt_projections = projections; await context.persist();
  const payload = JSON.stringify({ expected_input: context.inputTexts?.get(task.request_id) ?? null });
  const result = await new Promise((done, reject) => {
    const child = execFile(context.options.python, [AUDITOR, "--run-root", context.paths.root, "--request-id", task.request_id],
      { windowsHide: true, timeout: 30_000, maxBuffer: 2 * 1024 * 1024, env: { ...process.env, PYTHONIOENCODING: "utf-8", PYTHONDONTWRITEBYTECODE: "1" } },
      (error, stdout) => { try { const parsed = JSON.parse(stdout); if (error || parsed.ok === false) reject(new Error(safeCode(parsed.code) ?? "isolated_live.readonly_prompt_audit_failed")); else done(parsed); }
        catch { reject(new Error("isolated_live.prompt_audit_json_invalid")); } });
    child.stdin.end(payload);
  });
  task.prompt_audit = result; return { request_id: task.request_id, status: result.status, snapshot_count: result.snapshots?.length ?? 0, source: result.source };
}

async function exit(context, nativeApi = native) {
  need(context.peer && !context.closed && !context.peer.exitRequested && !context.owned.row.exit, "normal_exit_not_safe_or_already_attempted");
  await nativeApi.normalExit(context.peer, context.paths.root, "normal-exit");
  context.report.output_completion = await nativeApi.waitForOwnedCompletion(context.owned, { timeoutMs: 30_000 });
  need(context.report.output_completion.complete, "owned_process_outputs_not_complete");
  context.closed = true; context.report.status = context.unknown || context.ownerHold || context.paidHold ? "naturally_exited_with_hold" : "naturally_exited";
  context.report.normal_exit_observed = true; await context.persist(); return { normal_exit_observed: true, output_completion_complete: true };
}

export async function consumeNativePreviewImage(page, url, source, timeoutMs = 10_000) {
  need(typeof url === "string" && /^(?:http:\/\/yichen-attachment\.localhost|yichen-attachment:\/\/localhost)\/preview-[A-Za-z0-9_-]{1,120}$/.test(url),
    "native_image_url_invalid");
  need(/^[a-f0-9]{64}$/.test(source?.sha256 ?? "") && Number.isSafeInteger(source.byte_length) && source.byte_length > 0
    && source.byte_length <= 1024 * 1024 && Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 10_000, "native_image_observation_invalid");
  const requests = [];
  const sameUrl = request => request.url() === url;
  const imageGet = request => sameUrl(request) && request.method() === "GET" && request.resourceType() === "image";
  const record = request => { if (sameUrl(request)) requests.push(request); };
  page.on("request", record);
  try {
    // Use the production img-src path. DevTools observes its response; no fetch, interception, or policy override.
    const observed = page.waitForResponse(response => response.url() === url && imageGet(response.request()), { timeout: timeoutMs });
    const decode = page.evaluate(async ({ sourceUrl, timeout }) => {
      const image = new Image();
      let timer;
      try {
        image.src = sourceUrl;
        await Promise.race([image.decode(), new Promise((_, reject) => { timer = setTimeout(reject, timeout); })]);
        return { natural_width: image.naturalWidth, natural_height: image.naturalHeight };
      } catch { return null; }
      finally { clearTimeout(timer); }
    }, { sourceUrl: url, timeout: timeoutMs });
    const [network, decoded] = await Promise.allSettled([observed, decode]);
    need(network.status === "fulfilled", "native_image_response_unobserved");
    const response = network.value, request = response.request();
    need(requests.length === 1 && requests[0] === request && request.frame() === page.mainFrame()
      && response.url() === url && imageGet(request) && !request.redirectedFrom() && !request.redirectedTo(), "native_image_request_unbound");
    need(response.status() === 200 && response.headers()["content-type"]?.split(";")[0].trim().toLowerCase() === "image/png",
      "native_image_response_invalid");
    need(decoded.status === "fulfilled" && decoded.value?.natural_width === 128 && decoded.value.natural_height === 96, "native_image_decode_unproven");
    let bytes, bodyTimer;
    try {
      bytes = await Promise.race([response.body(), new Promise((_, reject) => { bodyTimer = setTimeout(reject, timeoutMs); })]);
    } catch { throw Error("isolated_live.native_image_response_body_unavailable"); }
    finally { clearTimeout(bodyTimer); }
    need(requests.length === 1, "native_image_request_unbound");
    need(Buffer.isBuffer(bytes) && bytes.byteLength === source.byte_length && hash(bytes) === source.sha256, "native_image_response_bytes_changed");
    return { sha256: source.sha256, byte_length: bytes.byteLength, ...decoded.value };
  } finally { page.off("request", record); }
}

function ownerPorts(context) {
  return { call: context.call, front: (path, body) => front(context, path, body),
    normalExit: native.normalExit, waitForOwnedCompletion: native.waitForOwnedCompletion, connectNative: native.connectNative,
    checkBackground: () => checkBackgroundMainWindow(context, "cdp_ready"),
    readyFrontend: () => waitForOwnerFrontend({ call: context.call, report: context.report }),
    syncPage: async () => {
      await context.peer.page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 });
      await context.peer.page.getByRole("navigation", { name: "当前工作区工具栏", exact: true }).waitFor({ state: "attached", timeout: 90_000 });
    },
    startSameData: async () => {
      const cdpPort = await native.availablePort();
      const child = spawn(context.options.executable, [...BACKGROUND_ARGUMENTS], { cwd: context.paths.installation,
        env: ownedEnvironment(context.paths, cdpPort), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
      const owned = native.observeOwnedChild(child, context.options.executable, context.paths.root, "reopen-app", {
        createWriter: (path, options) => redactingWriter(path, options, context.secrets),
      });
      return { owned, cdpPort };
    },
    createSyntheticPng: async () => Buffer.from(await context.peer.page.evaluate(() => {
      const canvas = document.createElement("canvas"); canvas.width = 128; canvas.height = 96;
      const brush = canvas.getContext("2d");
      brush.fillStyle = "#c2e9d9"; brush.fillRect(0, 0, 128, 96);
      brush.fillStyle = "#a73651"; brush.fillRect(16, 20, 48, 48);
      brush.fillStyle = "#246f95"; brush.fillRect(72, 28, 40, 40);
      return canvas.toDataURL("image/png").split(",")[1];
    }), "base64"),
    consumePreview: (url) => consumeNativePreviewImage(context.peer.page, url, context.report.image_reopen?.source),
    bridge: (operation, args) => bridge(context, operation, args, { readonly: true }),
    governance: (action, payload, options) => invokeOwnerGovernance(context, action, payload, options),
    localFiles: (command, args, options) => invokeOwnerLocalFiles(context, command, args, options),
    reacquireFrontend: async () => {
      const before = context.report.commands.length;
      const health = await front(context, "/api/health");
      return { health, native_embed_grant_observed: context.report.commands.slice(before)
        .some((row) => row.command === "beichen.frontend_embed_info" && row.outcome === "succeeded") };
    } };
}

export async function runStage(context, command, { privateVoicePorts = null, privateVoiceEnv = process.env } = {}) {
  need(command && typeof command === "object" && !Array.isArray(command) && typeof command.stage === "string", "stdin_command_invalid");
  const allowedKeys = { configure: ["stage", "api_key"], task: ["stage", "name", "prompt_file"], trace: ["stage", "request_id"], audit: ["stage", "request_id"],
    inspect: ["stage"], "document-sync": ["stage"], "public-keys": ["stage"], "notebook-owner": ["stage"], "active-note-restart": ["stage"], "persona-name": ["stage"],
    "local-files-owner": ["stage"], "image-publish": ["stage"], "image-reopen": ["stage"], "image-read": ["stage"], "memory-source": ["stage"], "memory-source-followup": ["stage"], "memory-maintain": ["stage"], "memory-maintain-followup": ["stage"], "private-voice": ["stage"], "private-voice-reuse": ["stage"], probe: ["stage"], short: ["stage"], status: ["stage"], exit: ["stage"] };
  need(allowedKeys[command.stage] && Object.keys(command).every((key) => allowedKeys[command.stage].includes(key)), "stdin_command_fields_invalid");
  const row = { stage: command.stage, started_at_utc: new Date().toISOString(), outcome: "started" }; context.report.stages.push(row);
  try {
    let result;
    switch (command.stage) {
      case "inspect": result = await inspect(context); break;
      case "document-sync": result = await documentSync(context); break;
      case "public-keys": result = await publicKeys(context); break;
      case "image-publish": result = await publishImage(context, ownerPorts(context)); break;
      case "image-reopen":
        need(context.report.image_reopen?.status === "published", "published_image_required_for_reopen");
        result = await runOwnedReopen(context, "reopen", ownerPorts(context)); break;
      case "image-read": result = await readImageAfterReopen(context, ownerPorts(context)); break;
      case "notebook-owner": case "active-note-restart": case "persona-name": case "local-files-owner": result = await runOwnerStage(context, command.stage, ownerPorts(context)); break;
      case "memory-source": case "memory-source-followup": case "memory-maintain": case "memory-maintain-followup": {
        // Explicit diagnostic followups may load a corrected caller while the private identity password stays in this process.
        const module = await import(`${new URL("./isolated-memory-stages-20261105.mjs", import.meta.url).href}?diagnostic=${nonce()}`);
        result = await module.runMemoryStage(context, command.stage, ownerPorts(context)); break;
      }
      case "configure": result = await configure(context, command); break;
      case "private-voice": result = await runPrivateVoice(context, privateVoicePorts, { env: privateVoiceEnv }); break;
      case "private-voice-reuse": result = await runPrivateVoiceReuse(context, privateVoicePorts); break;
      case "probe": result = await probe(context); break;
      case "short": result = await conversation(context, command, true); break;
      case "task": result = await conversation(context, command, false); break;
      case "trace": result = await trace(context, command); break;
      case "audit": result = await audit(context, command); break;
      case "exit": result = await exit(context); break;
      case "status": result = { status: context.report.status, configured: context.configured, unknown_submission: context.unknown, owner_hold: context.ownerHold === true,
        paid_hold: context.paidHold, tasks: context.report.tasks.map(({ name, request_id, stage, terminal }) => ({ name, request_id, stage, terminal })) }; break;
    }
    row.outcome = "succeeded";
    if (!context.closed && !context.unknown && !context.ownerHold && !context.paidHold
      && ["configure", "private-voice", "private-voice-reuse", "probe", "short", "task", "notebook-owner", "active-note-restart", "persona-name", "local-files-owner", "memory-source", "memory-source-followup", "memory-maintain", "memory-maintain-followup"].includes(command.stage)) context.report.status = `${command.stage}_completed_ready`;
    return scrub({ stage: command.stage, outcome: "succeeded", result }, context.secrets);
  } catch (error) { row.outcome = "failed"; row.code = scrub(safeFailure(error), context.secrets);
    return scrub({ stage: command.stage, outcome: "failed", code: row.code, unknown_submission: context.unknown, owner_hold: context.ownerHold === true, paid_hold: context.paidHold }, context.secrets); }
  finally { delete command.api_key; row.finished_at_utc = new Date().toISOString(); await context.persist(); }
}

export async function main(args = process.argv.slice(2)) {
  const options = parseArguments(args);
  if (options.describe) { console.log(JSON.stringify(description(), null, 2)); return; }
  if (!options.execute) { console.log(JSON.stringify(await preflight(options))); return; }
  const context = await start(options);
  console.log(JSON.stringify({ kind: KIND, status: context.report.status, report: join(options.root, "report.json"), pid: context.owned.row.pid, budget: BUDGET }));
  if (context.closed) { if (context.report.failure) process.exitCode = 1; return; }
  const input = createInterface({ input: process.stdin, terminal: false, crlfDelay: Infinity });
  for await (let line of input) {
    if (line.length > 32_768) { console.log(JSON.stringify({ outcome: "rejected", code: "isolated_live.stdin_line_too_large" })); continue; }
    let command;
    try { command = JSON.parse(line); } catch { console.log(JSON.stringify({ outcome: "rejected", code: "isolated_live.stdin_json_invalid" })); continue; }
    line = "";
    try { console.log(JSON.stringify(await runStage(context, command))); }
    catch { console.log(JSON.stringify({ outcome: "rejected", code: "isolated_live.stdin_command_invalid" })); }
    if (context.closed) { input.close(); break; }
  }
  if (!context.closed) {
    context.report.status = "HOLD_stdin_closed_original_app_retained"; await context.persist();
    console.log(JSON.stringify({ status: context.report.status, note: "Use the owned application's ordinary exit UI; no forced termination or automatic replay occurred." }));
    const completion = await context.owned.completion; context.report.output_completion = completion; await context.persist();
    await context.peer?.browser.close().catch(() => {});
  }
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try { await main(); } catch (error) { console.error(safeFailure(error)); process.exitCode = 2; }
}
