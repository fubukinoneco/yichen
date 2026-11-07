import { createHash, randomBytes } from "node:crypto";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";

const need = (condition, code) => { if (!condition) throw new Error(`isolated_memory.${code}`); };
const hash = (value) => createHash("sha256").update(JSON.stringify(value)).digest("hex");
const nonce = () => randomBytes(12).toString("hex");
const safeCode = (value) => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,159}$/.test(value) ? value : null;
const codeFor = (context, error) => safeCode(error?.message) ?? safeCode(context.report.commands?.at(-1)?.code)
  ?? "isolated_memory.original_operation_or_contract_failed";
const transientReads = new Set(["xingshi.formal.external_access_unknown", "xingshi.formal.external_access_changed",
  "xingshi.formal.diagnostics_not_bound", "xingshi.formal.storage_busy"]);
const pause = (ports, ms) => (ports.pause ?? ((delay) => new Promise((done) => setTimeout(done, delay))))(ms);

async function sameOwner(context, ports) {
  need(context.report.initial_data_empty === true && context.report.identity?.session_kind === "formal_device"
    && !context.closed && !context.unknown && !context.ownerHold && !context.configured, "fresh_unconfigured_owner_required");
  need(context.report.tasks.length === 0, "conversation_submission_refused");
  const auth = await ports.call("identity_auth_status", "identity.auth_status", {}, { readonly: true, timeoutMs: 10_000 });
  need(auth.phase === "authenticated" && auth.session_kind === "formal_device"
    && ["person_id", "device_id", "personal_workspace_id"].every((key) => auth[key] === context.report.identity[key]), "identity_changed");
  const runtime = await ports.call("beichen_runtime_status", "beichen.runtime_status", {}, { readonly: true, timeoutMs: 10_000 });
  need(runtime.phase === "normal_ready" && runtime.worker_mode === "normal" && runtime.person_id === auth.person_id
    && Number.isSafeInteger(runtime.identity_epoch) && Number.isSafeInteger(runtime.worker_generation), "normal_worker_required");
  return { person_id: runtime.person_id, identity_epoch: runtime.identity_epoch, worker_generation: runtime.worker_generation };
}

export function requireNoModelRoutes(catalog, settings, providers, module01) {
  need(Array.isArray(catalog?.channels) && catalog.channels.every((row) => row.api_key_present === false
    && row.credential_ref_present === false), "hub_credential_or_unknown_state_refused");
  need(settings?.roles && Object.values(settings.roles).every((role) => role === null || role?.enabled === false), "enabled_model_role_refused");
  need(Array.isArray(catalog.routes) && catalog.routes.every((route) => Array.isArray(route.operations)), "hub_route_catalog_required");
  const chat = catalog.routes.filter((route) => route.operations.includes("chat"));
  need(chat.every((route) => route.selectable === false && route.activatable === false), "runnable_chat_route_refused");
  need(module01?.personality_model?.binding === null, "primary_model_binding_refused");
  need(providers?.schema_version === "2.0" && Array.isArray(providers.channels)
    && providers.channels.every((row) => row.channel?.enabled === false), "enabled_workbench_channel_refused");
  return { hub_enabled_templates: catalog.channels.filter((row) => row.enabled === true).length, hub_runnable_chat_routes: 0,
    workbench_enabled_channels: 0, configured_primary: false, enabled_model_roles: 0, provider_calls_dispatched_by_stage: 0 };
}

async function zeroModels(context, ports, record, slot) {
  const catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings"), module01 = await ports.front("/api/module01/settings");
  const providers = await ports.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}, { readonly: true });
  record[slot] = requireNoModelRoutes(catalog, settings, providers, module01);
  record[slot].workbench_listing = await observeUnusedWorkbench(context, ports);
  const health = await ports.front("/api/health");
  need(health?.hub?.accepting_events === true && ["active_runs", "queued_runs", "waiting_runs", "response_queue_size"]
    .every((key) => health.hub[key] === 0), "hub_not_idle");
}

export async function observeUnusedWorkbench(context, ports) {
  const journal = context.report.bridge_commands, before = Array.isArray(journal) ? journal.length : -1;
  try {
    const tasks = await ports.bridge("tasks", ["--limit", "50"]);
    need(tasks?.schema_version === "2.0" && Array.isArray(tasks.tasks) && tasks.tasks.length === 0 && tasks.next_cursor === null,
      "nonempty_or_unavailable_workbench_refused");
    return { status: "observed_empty", complete_listing: true, observed_rows: 0 };
  } catch (error) {
    const row = before >= 0 && context.report.bridge_commands === journal && journal.length === before + 1 ? journal[before] : null;
    need(row?.operation === "tasks" && row.outcome === "rejected" && row.code === "llm.workbench.runtime_not_started"
      && row.diagnostic?.stage === "server_rejection" && context.report.initial_data_empty === true
      && context.report.tasks.length === 0 && !context.configured && !context.unknown, "workbench_observation_failed");
    // Management catalogs exist before the unused task runtime. This is not an empty-task result or an idle lease.
    return { status: "not_started", complete_listing: false, observed_rows: null, code: row.code,
      no_task_submission_by_this_new_owner_runner: true };
  }
}

async function pdi(context, ports, action, args, binding, mutationId = null) {
  const result = await ports.call("personal_conversation_invoke", "conversation.personal.invoke", {
    workspace_id: context.report.identity.personal_workspace_id, content_id: "conversation.personal", action,
    effect: mutationId === null ? "read_only" : "mutation", ...(mutationId === null ? {} : { idempotency_key: mutationId }),
    arguments: { ...args, ...(binding == null ? {} : { expected_binding: binding }) },
  }, { readonly: mutationId === null, timeoutMs: 20_000 });
  need(result?.content_id === "conversation.personal" && result.action === action, "pdi_result_binding_invalid");
  return result.data;
}

async function readRecover(context, ports, record, phase, read, pauses = [0, 250, 500, 1000, 2000, 4000]) {
  const observations = record.read_observations ??= [];
  for (let index = 0; index < pauses.length; index++) {
    if (pauses[index]) await pause(ports, pauses[index]);
    const observation = { phase, attempt: index + 1, after_delay_ms: pauses[index], outcome: "submitted" };
    observations.push(observation);
    try { const result = await read(); observation.outcome = "succeeded"; return result; }
    catch (error) {
      const code = codeFor(context, error); observation.outcome = "rejected"; observation.code = code;
      need(error.semantic === true && transientReads.has(code) && index + 1 < pauses.length, "read_failed_no_mutation_replay");
      await sameOwner(context, ports);
    } finally { await context.persist(); }
  }
}

function accessFact(context, value) {
  need(value?.schema_version === 1 && value.state === "available" && Number.isSafeInteger(value.runtime_generation)
    && value.person_id === context.report.identity.person_id
    && value.personal_workspace_id === context.report.identity.personal_workspace_id, "external_access_not_available");
  return { state: value.state, runtime_generation: value.runtime_generation, lifecycle_token_sha256: hash(value.lifecycle_token) };
}

function targetFact(value, id) {
  need(value?.canonical_memory_id === id && value.zones?.canonical_memory_id === id && typeof value.modified_at === "string"
    && Number.isFinite(Date.parse(value.modified_at)) && typeof value.workspace_id === "string"
    && Array.isArray(value.zones.body_parts) && value.zones.body_parts.length > 0, "memory_target_invalid");
  return { canonical_memory_id: id, modified_at: value.modified_at, created_at: value.created_at,
    workspace_id: value.workspace_id, zones_sha256: hash(value.zones), body_sha256: hash(value.zones.body_parts),
    source_identity_sha256: hash(value.zones.source_identity), relations_sha256: hash(value.zones.relations) };
}

async function traceMetadata(context, ports, record) {
  const trace = await ports.front("/api/trace?limit=500");
  need(Array.isArray(trace?.records) && trace.records.length < 500, "trace_coverage_incomplete");
  const model = trace.records.filter((row) => row.category === "llm_request" || row.name === "llm.request.submitting");
  record.trace_metadata = { records: trace.records.length, complete_current_owner_metadata_page: true, model_requests: model.length,
    categories: Object.fromEntries([...new Set(trace.records.map((row) => row.category))].sort()
      .map((category) => [category, trace.records.filter((row) => row.category === category).length])) };
  need(model.length === 0, "unexpected_model_request");
}

async function memorySource(context, ports, record) {
  record.worker_before = await sameOwner(context, ports);
  await zeroModels(context, ports, record, "zero_model_before");
  const before = await ports.front("/api/framework/settings");
  need(Number.isSafeInteger(before?.revision) && before.join_connected_servers === false
    && before.group_require_trigger === true && Array.isArray(before.group_regex_triggers) && before.group_regex_triggers.length === 0,
  "fresh_untriggered_framework_settings_required");
  const candidate = { expected_revision: before.revision, group_require_trigger: true, group_regex_triggers: [], join_connected_servers: true };
  record.mutation_started = true; record.phase = "framework_receive_enable_dispatch_attempted"; await context.persist();
  const configured = await ports.front("/api/framework/settings", candidate);
  need(configured?.revision === before.revision + 1 && configured.join_connected_servers === true
    && configured.group_require_trigger === true && configured.group_regex_triggers?.length === 0, "framework_receive_enable_not_confirmed");
  record.framework = { before_revision: before.revision, after_revision: configured.revision, join_connected_servers: true,
    group_require_trigger: true, group_regex_triggers: [], model_configuration_modified: false, network_listener_opened: false };
  const scope = await pdi(context, ports, "personal.context", {});
  need(scope?.workspace_id === context.report.identity.personal_workspace_id && /^[a-f0-9]{64}$/.test(scope.binding_fence ?? "")
    && scope.can_manage_groups === true && scope.native_author?.actor_kind === "human", "native_local_conversation_context_required");
  const binding = scope.binding_fence;
  record.phase = "waiting_for_original_framework_pump";
  let directory;
  for (let attempt = 0; attempt < 30; attempt++) {
    const participants = await pdi(context, ports, "pdi.participants", { cursor: null, limit: 40 }, binding);
    need(Array.isArray(participants?.participants) && participants.next_cursor === null, "participant_page_invalid");
    const accepting = participants.participants.filter((row) => row.participant?.actor_kind === "ai" && row.accepting === true
      && row.participant.source_device_id === context.report.identity.device_id
      && row.participant.source_workspace_id === context.report.identity.personal_workspace_id);
    record.pump_observations = attempt + 1;
    if (accepting.length === 1) { directory = await pdi(context, ports, "pdi.directory", { cursor: null, limit: 40 }, binding); break; }
    await pause(ports, 1000);
  }
  need(/^[a-f0-9]{32}$/.test(directory?.public_conversation_id ?? ""), "original_framework_pump_not_ready_no_message_dispatched");
  const marker = `MEMORY_ACCEPT_20261105_${nonce()}`, body = `${marker} Synthetic isolated public-room memory acceptance. No reply is requested.`;
  const mutationId = randomBytes(16).toString("hex");
  record.message = { mutation_id: mutationId, conversation_id: directory.public_conversation_id, body_sha256: hash(body), dispatches: 1 };
  record.phase = "public_message_dispatch_attempted"; await context.persist();
  const published = await pdi(context, ports, "pdi.publish", { conversation_id: directory.public_conversation_id, mutation_id: mutationId, body }, binding, mutationId);
  need(published?.status === "published" && published.mutation_id === mutationId && published.message?.body === body
    && published.message.conversation_id === directory.public_conversation_id && isDeepStrictEqual(published.message.author, scope.native_author),
  "original_public_message_receipt_invalid");
  record.message.message_id = published.message.message_id;
  record.phase = "public_message_acknowledged_waiting_formal_ingest";
  let id;
  for (let attempt = 0; attempt < 30; attempt++) {
    const result = await readRecover(context, ports, record, "source_query", () => ports.call("xingshi_formal_business_query", "xingshi.formal.business.query",
      { dataset: "formal_memory", query_text: marker, limit: 2, offset: 0, max_output_bytes: 16384 }, { readonly: true, timeoutMs: 10_000 }));
    need(Array.isArray(result?.records) && result.records.length <= 1 && result.truncated === false, "synthetic_memory_query_invalid");
    record.ingest_observations = attempt + 1;
    if (result.records.length === 1) { id = result.records[0].canonical_memory_id ?? result.records[0].record_id; break; }
    await pause(ports, 3000);
  }
  need(typeof id === "string" && id.length > 0, "original_public_message_not_ingested_no_maintenance_dispatched");
  const target = await readRecover(context, ports, record, "source_target", () => ports.call("xingshi_formal_memory_maintenance_target",
    "xingshi.formal.memory.maintenance.target", { canonical_memory_id: id }, { readonly: true, timeoutMs: 10_000 }));
  need(JSON.stringify(target.zones.body_parts).includes(marker), "target_does_not_contain_original_synthetic_message");
  record.target = targetFact(target, id);
  Object.defineProperty(context, "privateMemory", { value: { marker, target }, enumerable: false });
  await zeroModels(context, ports, record, "zero_model_after");
  await traceMetadata(context, ports, record);
  record.phase = "real_public_source_and_formal_target_observed";
  return { source: "normal_native_personal_public_room", canonical_memory_id: id, message_dispatches: 1, model_requests: 0,
    network_listener_opened: false, fixture_ingest_or_direct_pg_used: false };
}

async function memoryMaintain(context, ports, record) {
  need(["memory-source", "memory-source-followup"].some((stage) => context.report.memory_acceptance?.[stage]?.status === "passed")
    && context.privateMemory?.target, "real_source_stage_required");
  record.worker_before = await sameOwner(context, ports);
  await zeroModels(context, ports, record, "zero_model_before");
  const id = context.privateMemory.target.canonical_memory_id;
  const before = await ports.call("xingshi_formal_memory_maintenance_target", "xingshi.formal.memory.maintenance.target",
    { canonical_memory_id: id }, { readonly: true });
  need(isDeepStrictEqual(before, context.privateMemory.target), "original_memory_changed_before_maintenance");
  record.before = targetFact(before, id);
  const access = await ports.call("xingshi_external_access_status", "xingshi.formal.external_access.status", {}, { readonly: true });
  record.access_before = accessFact(context, access);
  const overview = await ports.call("xingshi_manual_status", "xingshi.manual.status", {}, { readonly: true });
  need(overview?.kind === "overview" && Array.isArray(overview.tasks) && overview.tasks.every((row) => row.active_run == null), "unexpected_formal_run_before_maintenance");
  record.manual_before = { kind: overview.kind, task_count: overview.tasks.length, active_runs: 0 };
  const authorization = await ports.governance("tool_approval_settings", undefined, { readonly: true });
  const hint = authorization?.protected_actor_hint;
  need(hint?.schema_version === 1 && hint.reauth_available === true && typeof hint.actor_person_id === "string"
    && hint.actor_person_id.length > 0 && typeof context.privateAuth?.passphrase === "string", "native_password_reauthentication_unavailable");
  const zones = structuredClone(before.zones);
  zones.path.activity_scope = `memory-accept-20261105-${nonce()}`;
  record.expected_zones_sha256 = hash(zones); record.only_changed_field = "zones.path.activity_scope";
  record.mutation_started = true; record.phase = "memory_maintain_dispatch_attempted"; await context.persist();
  const saved = await ports.call("xingshi_formal_memory_maintain", "xingshi.formal.memory.maintain", {
    actor_person_id: hint.actor_person_id, password: context.privateAuth.passphrase, canonical_memory_id: id,
    expected_modified_at: before.modified_at, action: "update", zones, reason: "Synthetic isolated native maintenance/wake acceptance only.",
  });
  record.phase = "memory_maintain_acknowledged";
  const receipt = saved?.receipt;
  need(receipt?.canonical_memory_id === id && receipt.workspace_id === before.workspace_id && receipt.action === "update"
    && receipt.origin_kind === "human_revision" && receipt.actor_person_id === hint.actor_person_id
    && typeof receipt.reauth_receipt_id === "string" && /^[a-f0-9]{64}$/.test(receipt.candidate_sha256 ?? "")
    && receipt.authentication_source?.kind === "native_identity_login_v1"
    && receipt.authentication_source.formal_identity_person_id === context.report.identity.person_id
    && receipt.authentication_source.device_id === context.report.identity.device_id, "native_maintenance_receipt_binding_invalid");
  need(saved.target?.modified_at !== before.modified_at && isDeepStrictEqual(saved.target.zones, zones), "maintenance_candidate_or_revision_mismatch");
  record.receipt = { action: receipt.action, origin_kind: receipt.origin_kind, actor_person_id: receipt.actor_person_id,
    reauth_receipt_id: receipt.reauth_receipt_id, candidate_sha256: receipt.candidate_sha256,
    authentication_source_kind: receipt.authentication_source.kind, original_dispatches: 1 };
  record.saved = targetFact(saved.target, id); await context.persist();
  const after = await readRecover(context, ports, record, "immediate_target_after_wake", () => ports.call("xingshi_formal_memory_maintenance_target",
    "xingshi.formal.memory.maintenance.target", { canonical_memory_id: id }, { readonly: true, timeoutMs: 10_000 }));
  need(isDeepStrictEqual(after, saved.target), "original_maintenance_readback_changed");
  const refreshed = await readRecover(context, ports, record, "manual_refresh_after_wake", () => ports.call("xingshi_manual_status",
    "xingshi.manual.status", {}, { readonly: true, timeoutMs: 10_000 }));
  need(refreshed?.kind === "overview" && refreshed.tasks?.length === overview.tasks.length
    && refreshed.tasks.every((row) => row.active_run == null), "manual_refresh_not_confirmed");
  record.manual_after = { kind: refreshed.kind, task_count: refreshed.tasks.length, active_runs: 0 };
  const accessAfter = await ports.call("xingshi_external_access_status", "xingshi.formal.external_access.status", {}, { readonly: true });
  record.access_after = accessFact(context, accessAfter);
  need(accessAfter.runtime_generation > access.runtime_generation, "maintenance_wake_not_observed");
  record.worker_after = await sameOwner(context, ports);
  need(isDeepStrictEqual(record.worker_after, record.worker_before), "beichen_owner_or_worker_changed");
  await zeroModels(context, ports, record, "zero_model_after");
  await traceMetadata(context, ports, record);
  record.phase = "maintenance_wake_target_and_manual_refresh_confirmed";
  return { canonical_memory_id: id, native_maintenance_and_reauthentication_confirmed: true, original_dispatches: 1,
    wake_generation_before: access.runtime_generation, wake_generation_after: accessAfter.runtime_generation,
    exact_seven_zone_readback: true, manual_status_refreshed: true, model_requests: 0,
    concurrent_organizer_run_or_full_app_reopen_claimed: false };
}

export async function runMemoryStage(context, stage, ports) {
  need(["memory-source", "memory-source-followup", "memory-maintain", "memory-maintain-followup"].includes(stage), "unsupported_stage");
  const records = context.report.memory_acceptance ??= {};
  need(!records[stage]?.attempt_started, "stage_already_attempted_no_replay");
  const baseStage = stage.replace(/-followup$/, "");
  if (stage !== baseStage) {
    const original = records[baseStage];
    need(original?.status === "failed" && original.mutation_started === false && !context.unknown && !context.ownerHold,
      "followup_requires_proven_pre_mutation_failure");
  }
  const record = records[stage] = { status: "checking", attempt_started: true, phase: "preconditions", mutation_started: false,
    started_at_utc: new Date().toISOString(), model_calls_dispatched: 0, automatic_mutation_retries: 0 };
  await context.persist();
  try {
    const result = baseStage === "memory-source" ? await memorySource(context, ports, record) : await memoryMaintain(context, ports, record);
    record.status = "passed"; return result;
  } catch (error) {
    record.status = context.unknown ? "HOLD" : "failed"; record.failure_code = codeFor(context, error);
    if (record.mutation_started) { context.ownerHold = true; record.new_business_writes_held_for_review = true; context.report.status = "HOLD_memory_stage_requires_review"; }
    if (context.peer?.page) {
      const path = join(context.paths.root, `${stage}-failure.png`);
      try { await context.peer.page.screenshot({ path, fullPage: true, timeout: 10_000 }); record.failure_screenshot = path; }
      catch { record.failure_screenshot_unavailable = true; }
    }
    throw error;
  } finally { record.finished_at_utc = new Date().toISOString(); await context.persist(); }
}
