import { lstat, open, realpath, writeFile } from "node:fs/promises";
import { basename, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { downloadInstalledSpeechAttachment, installedSpeechWaveMetrics, jsonRequest, loadVoiceTestConfig,
  VOICE_TEST_CONFIG_ENV, waitForOwnerFrontend } from "./internal-release-owner-readback.mjs";
import { pathKey } from "./native-session.mjs";

const WORKSPACE = fileURLToPath(new URL("../../", import.meta.url));
const CHANNEL = "gpt_sovits_minimal", MODEL = "gpt_sovits_minimal_v2proplus";
const CHUNK = 1024 * 1024, IMPORT_WAIT = 180_000;
const SYNTHESIS_TEXT = "\u4f60\u597d\u3002";
export const PRIVATE_VOICE_DESCRIPTION = Object.freeze({ stage: "private-voice", opt_in: true,
  prerequisite: "This run's fresh normal owner and an already saved primary route; this stage creates or invokes no primary/provider.",
  operations: "One standard native private-pair import, then one CPU synthesis; no prewarm or replay.",
  fixed_readonly_inputs: 3, test_config_env: VOICE_TEST_CONFIG_ENV, verification_external_model_calls: 0, http_envelope_ms: 120_000,
  service_cpu_policy_ms: 90_000, service_policy_source: "approved_product_source_not_live_timeout_probe" });
const CONFIG_FIELDS = ["channel_id", "provider_id", "adapter", "channel_role", "system_managed", "native_web_search_enabled", "enabled",
  "base_url", "auth_kind", "max_concurrent", "headers", "models", "options"];
const CREDENTIAL_FLAGS = ["api_key_present", "api_key_configured", "credential_ref_present"];
const READS = new Set(["/api/settings", "/api/llm/channels", "/api/llm/sovits/imports"]);
const WRITES = new Set(["/api/settings", "/api/llm/channels", "/api/llm/sovits/imports", "/api/llm/sovits/imports/chunk",
  "/api/llm/sovits/imports/complete", "/api/test/speech/synthesize"]);
const need = (value, code) => { if (!value) throw new Error(`voice_live.${code}`); };
const code = value => typeof value === "string" && /^[A-Za-z][A-Za-z0-9_.-]{0,159}$/.test(value) ? value : null;
const clone = value => structuredClone(value);
const samePath = (a, b) => typeof a === "string" && typeof b === "string" && pathKey(a) === pathKey(b);
const inside = (root, path) => { const part = relative(resolve(root), resolve(path)); return !!part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`); };
// An acknowledged external-provider failure does not make unrelated local speech unsafe.
const known = context => !context.closed && !context.unknown && !context.ownerHold
  && !context.peer?.exitRequested && !context.owned?.row?.exit;
const terminal = state => ["succeeded", "failed", "cancelled"].includes(state);

function configuration(channel) {
  const result = Object.fromEntries(CONFIG_FIELDS.filter(key => Object.hasOwn(channel, key)).map(key => [key, clone(channel[key])]));
  for (const model of result.models ?? []) for (const key of ["operations", "capabilities"])
    if (Array.isArray(model[key])) model[key].sort();
  return result;
}

function channelMap(catalog) {
  need(Array.isArray(catalog?.channels) && catalog.channels.every(row => typeof row.channel_id === "string")
    && new Set(catalog.channels.map(row => row.channel_id)).size === catalog.channels.length, "channel_catalog_invalid");
  return Object.fromEntries(catalog.channels.map(row => [row.channel_id, { ...configuration(row),
    ...Object.fromEntries(CREDENTIAL_FLAGS.filter(key => Object.hasOwn(row, key)).map(key => [key, row[key]])) }]));
}

function target(catalog) {
  channelMap(catalog);
  const rows = catalog.channels.filter(row => row.channel_id === CHANNEL);
  need(rows.length === 1 && rows[0].adapter === CHANNEL && rows[0].channel_role === "tts"
    && rows[0].auth_kind === "none" && !rows[0].api_key_present && !rows[0].credential_ref_present
    && Array.isArray(rows[0].models) && rows[0].models.filter(model => model.operations?.includes("text_to_speech")).length === 1
    && rows[0].models.some(model => model.model_id === MODEL && model.operations?.includes("text_to_speech")), "native_channel_required");
  return rows[0];
}

function privateVoice(catalog, voiceId, referenceText) {
  // Package catalog status stays not_verified; adapter health owns inference readiness.
  const channel = target(catalog), voice = channel.local_voice_catalog?.find(row => row.voice_id === voiceId);
  need(voice?.status === "not_verified" && voice.weights?.gpt === "GPT.ckpt" && voice.weights.sovits === "SoVITS.pth"
    && voice.reference?.audio === "reference.wav" && voice.reference.text === referenceText && voice.reference.language === "zh"
    && voice.reference_status === "embedded" && !Object.hasOwn(channel.options?.references ?? {}, voiceId), "private_voice_reference_not_confirmed");
  return channel;
}

async function ordinary(path, directory = false, canonical = true) {
  const info = await lstat(path, { bigint: true });
  need(!info.isSymbolicLink() && (directory ? info.isDirectory() : info.isFile())
    && (!canonical || samePath(path, await realpath(path))), "ordinary_path_required");
  return info;
}

const sameFile = (a, b) => ["size", "mtimeNs", "dev", "ino"].every(key => a[key] === b[key]);

async function input(inputs, slot) {
  const spec = inputs.find(row => row.slot === slot);
  need(spec, "fixed_input_slot_required");
  // Keep the approved drive spelling; pin the read-only file handle instead.
  const before = await ordinary(spec.path, false, false);
  need(before.size === BigInt(spec.bytes), "fixed_input_size_changed");
  const handle = await open(spec.path, "r");
  try { need(sameFile(before, await handle.stat({ bigint: true })), "fixed_input_replaced"); }
  catch (error) { await handle.close(); throw error; }
  return { bytes: spec.bytes,
    chunk: async (offset, length) => {
      need(Number.isSafeInteger(offset) && Number.isSafeInteger(length) && offset >= 0 && length > 0 && length <= CHUNK
        && offset + length <= spec.bytes, "input_read_bound_invalid");
      const bytes = Buffer.alloc(length); let read = 0;
      while (read < length) { const row = await handle.read(bytes, read, length - read, offset + read);
        need(row.bytesRead > 0, "fixed_input_short_read"); read += row.bytesRead; }
      return bytes.toString("base64");
    },
    unchanged: async () => sameFile(before, await handle.stat({ bigint: true })) && sameFile(before, await ordinary(spec.path, false, false)),
    close: () => handle.close() };
}

function standardPorts(context, inputs = []) {
  let grant;
  // The first argument is the real Tauri IPC identifier, never a diagnostic label.
  const call = (ipcName, command, payload = {}) => context.call(ipcName, command, payload, { readonly: true, timeoutMs: 10_000 });
  const frontend = async () => {
    if (!grant) {
      const info = await waitForOwnerFrontend({ call, report: context.report });
      let url; try { url = new URL(info.url); } catch { throw new Error("voice_live.frontend_grant_invalid"); }
      const token = new URLSearchParams(url.hash.slice(1)).get("access_token");
      need(url.protocol === "http:" && url.hostname === "127.0.0.1" && !url.username && !url.password
        && /^[a-f0-9]{64}$/.test(token ?? ""), "frontend_grant_invalid");
      context.secrets.add(token); grant = { url, token };
    }
    return grant;
  };
  return { now: Date.now, pause: ms => new Promise(done => setTimeout(done, ms)), call,
    scope: async () => { for (const path of [context.paths.root, context.paths.data, context.paths.installation]) await ordinary(path, true); },
    claim: (name = "voice.claim") => {
      need(["voice.claim", "voice-reuse.claim"].includes(name), "claim_name_invalid");
      return writeFile(join(context.paths.root, name), "private-voice\n", { flag: "wx" });
    },
    openInput: slot => input(inputs, slot),
    front: async (path, body) => {
      need((body === undefined ? READS : WRITES).has(path) && (body === undefined || known(context)), "owner_operation_not_safe");
      const { url, token } = await frontend();
      return jsonRequest(new URL(path, url.origin), { method: body === undefined ? "GET" : "POST",
        headers: { "X-Yichen-Embed-Token": token }, body, journal: context.report.owner_http_commands ??= [] });
    },
    download: async generated => { const { url, token } = await frontend();
      return downloadInstalledSpeechAttachment(url, token, generated, context.report.owner_http_commands ??= []); } };
}

function ownerScope(context) {
  need(known(context) && context.report?.kind === "isolated_live_acceptance_20261104" && context.report.initial_data_empty === true,
    "fresh_known_context_required");
  need(["root", "data", "installation"].every(key => typeof context.paths?.[key] === "string")
    && inside(join(WORKSPACE, ".validation"), context.paths.root)
    && /^beichen-live-20261104-[a-z0-9-]{1,64}$/.test(basename(context.paths.root))
    && samePath(context.paths.data, join(context.paths.root, "data")), "isolated_data_scope_required");
  const identity = context.report.identity;
  need(identity?.session_kind === "formal_device" && /^[a-f0-9]{64}$/.test(identity.person_id ?? "")
    && /^[a-f0-9]{32}$/.test(identity.device_id ?? "") && /^[a-f0-9]{32}$/.test(identity.personal_workspace_id ?? ""), "normal_owner_required");
  need(context.report.tasks?.every(row => row.stage === "terminal_acknowledged" && row.acknowledged === true
    && ["completed", "failed", "cancelled"].includes(row.terminal)), "unsettled_conversation_blocks_voice");
}

function initialScope(context) {
  ownerScope(context);
  need(!context.privateVoiceAttempted && !context.report.private_voice
    && (context.report.stages ?? []).filter(row => row.stage === "private-voice").length <= 1, "stage_already_attempted_no_replay");
}

function taskView(inputs, value, taskId, received) {
  need(value?.kind === "native_pair" && /^import-[a-f0-9]{32}$/.test(value.task_id ?? "")
    && (taskId === null || value.task_id === taskId) && value.inference_verified === false
    && Array.isArray(value.files) && value.files.length === 3, "import_receipt_invalid_no_replay");
  for (const spec of inputs) {
    const matches = value.files.filter(row => row.slot === spec.slot), row = matches[0];
    need(matches.length === 1 && row.file_name === spec.name && row.size_bytes === spec.bytes
      && row.received_bytes === received[spec.slot], "upload_receipt_invalid_no_replay");
  }
  return value;
}

function effectiveReceipt(catalog, voiceId, requestIndex = 1) {
  const health = catalog.runtime?.channels?.[CHANNEL], value = health?.effective;
  // Native workers expose auxiliary G2PW ORT sessions, not ONNX voice inference.
  need(health?.status === "ready" && health.verified_inference === true && health.voice === voiceId && health.mode === "cpu_fp32"
    && value?.ok === true && value.voice === voiceId && value.backend === "minimal_native" && value.effective_mode === "cpu_fp32"
    && value.effective_options?.mode === "cpu_fp32" && value.effective_options.num_threads === 4
    && value.torch_version === "2.10.0+cpu" && value.torch_num_threads === 4 && value.detected_precision === "float32"
    && value.engine_loads === 1 && value.request_index === requestIndex && value.engine_reused === (requestIndex > 1)
    && Number.isSafeInteger(value.worker_pid) && value.worker_pid > 0 && Array.isArray(value.sessions) && value.sessions.length > 0
    && value.sessions.every(row => row.cuda_requested === false && row.providers?.includes("CPUExecutionProvider")
      && !row.providers.includes("CUDAExecutionProvider")), "private_native_effective_receipt_invalid");
  return { backend: "minimal_native", mode: "cpu_fp32", torch_version: value.torch_version, precision: "float32",
    engine_loads: 1, request_index: requestIndex, engine_reused: requestIndex > 1, worker_pid: value.worker_pid };
}

export async function runPrivateVoice(context, ports = null, { env = process.env } = {}) {
  initialScope(context);
  context.privateVoiceAttempted = true;
  const { inputs, reference, referenceText } = await loadVoiceTestConfig(env, { requirePair: true });
  ownerScope(context);
  const record = context.report.private_voice = { schema_version: 1, status: "started", phase: "owner_preflight",
    counters: { import_begin_attempted: 0, chunks_attempted: 0, chunks_accepted: 0, complete_attempted: 0,
      channel_save_attempted: 0, tts_save_attempted: 0, synthesis_attempted: 0, prewarm_calls: 0, external_model_calls: 0 },
    files: inputs.map(row => ({ slot: row.slot, bytes: row.bytes, uploaded_bytes: 0, unchanged: null })),
    http_envelope_ms: 120_000, service_cpu_policy_ms: 90_000, actual_service_deadline_observed: false,
    inference_verified_by_import: false, weight_hashes_recomputed: false };
  const opened = []; let failure = null;
  ports ??= standardPorts(context, inputs);
  const persist = () => context.persist();
  const request = async (path, body) => {
    need((body === undefined ? READS : WRITES).has(path) && (body === undefined || known(context)), "owner_operation_not_safe");
    try { return await ports.front(path, body); }
    catch (error) {
      const rejected = error?.httpObservation?.outcome === "rejected";
      record.remote_code = code(error?.httpObservation?.code);
      if (!rejected) { context.unknown = true; context.report.status = "HOLD"; }
      throw new Error(rejected ? "voice_live.owner_request_rejected_no_replay" : "voice_live.owner_transport_unknown_no_replay");
    }
  };
  const dispatch = async (counter, phase, path, body) => {
    record.phase = phase; record.counters[counter]++; await persist(); return request(path, body);
  };
  try {
    await ports.scope();
    try { await ports.claim(); } catch { throw new Error("voice_live.stage_claim_unconfirmed_no_replay"); }
    await persist();
    const auth = await ports.call("identity_auth_status", "identity.auth_status", {});
    need(auth.phase === "authenticated" && auth.session_kind === "formal_device"
      && ["person_id", "device_id", "personal_workspace_id"].every(key => auth[key] === context.report.identity[key]), "owner_changed");
    const location = await ports.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
    need(samePath(location.data_root, context.paths.data) && samePath(location.program_root, context.paths.installation)
      && /^[a-f0-9]{64}$/.test(context.report.native_location?.build_id ?? "")
      && location.release?.build_id === context.report.native_location?.build_id, "native_scope_changed");
    const catalog = await request("/api/llm/channels"), settings = await request("/api/settings"), original = target(catalog);
    const primary = settings.roles?.primary_chat, primaryChannel = catalog.channels.find(row => row.channel_id === primary?.channel_id);
    need(settings.selected_route_valid === true && primary && primary.enabled !== false && primaryChannel?.enabled === true
      && primaryChannel.models?.some(row => row.model_id === primary.model_id && row.operations?.includes("chat")), "primary_route_required");
    need(Array.isArray(original.local_runtime_binary_modes) && original.local_runtime_binary_modes.includes("cpu_fp32")
      && !catalog.runtime?.channels?.[CHANNEL]?.inference_running, "cpu_runtime_not_declared_or_busy");
    const availability = await request("/api/llm/sovits/imports");
    need(availability.capabilities?.native_pair?.available === true && availability.capabilities.chunk_bytes === CHUNK
      && Number.isSafeInteger(availability.capabilities.max_weight_bytes) && availability.capabilities.max_weight_bytes <= 1024 ** 3
      && inputs.filter(row => row.slot !== "reference").every(row => row.bytes <= availability.capabilities.max_weight_bytes)
      && Number.isSafeInteger(availability.capabilities.max_reference_bytes) && availability.capabilities.max_reference_bytes >= reference.bytes
      && availability.capabilities.max_reference_bytes <= 8 * 1024 ** 2
      && availability.recovery_required === false && Array.isArray(availability.tasks) && availability.tasks.length === 0
      && Array.isArray(original.local_voice_catalog), "fresh_importer_not_ready");
    const before = channelMap(catalog), rolesBefore = clone(settings.roles), received = { gpt: 0, sovits: 0, reference: 0 };
    record.preflight = { owner_and_data_bound: true, existing_primary_preserved: true, native_cpu_declared: true,
      existing_voice_catalog: original.local_voice_catalog.map(row => ({
        voice_id: /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/.test(row.voice_id ?? "") ? row.voice_id : null, status: code(row.status) })) };
    for (const spec of inputs) {
      let file; try { file = await ports.openInput(spec.slot); }
      catch { record.failed_input_slot = spec.slot; throw new Error("voice_live.fixed_input_unavailable"); }
      opened.push({ spec, file }); need(file.bytes === spec.bytes, "fixed_input_size_changed");
    }
    let task = taskView(inputs, await dispatch("import_begin_attempted", "import_begin", "/api/llm/sovits/imports", {
      kind: "native_pair", channel_id: CHANNEL,
      files: inputs.map(row => ({ slot: row.slot, file_name: row.name, size_bytes: row.bytes })),
      reference: { text: referenceText, language: "zh" },
    }), null, received);
    need(task.state === "uploading" && task.selected === false && task.voice_id === null, "new_import_task_not_confirmed");
    record.import_task_id = task.task_id;
    for (const { spec, file } of opened) {
      for (let offset = 0; offset < spec.bytes; offset += CHUNK) {
        need(known(context), "owner_operation_not_safe");
        const amount = Math.min(CHUNK, spec.bytes - offset), content = await file.chunk(offset, amount);
        need(typeof content === "string" && content.length === 4 * Math.ceil(amount / 3), "input_chunk_invalid");
        const result = await dispatch("chunks_attempted", "upload", "/api/llm/sovits/imports/chunk", {
          task_id: task.task_id, slot: spec.slot, offset, content_base64: content });
        received[spec.slot] += amount; task = taskView(inputs, result, record.import_task_id, received);
        need(task.state === "uploading", "upload_state_unconfirmed_no_replay");
        record.counters.chunks_accepted++; record.files.find(row => row.slot === spec.slot).uploaded_bytes = received[spec.slot];
      }
      need(await file.unchanged(), "fixed_input_metadata_changed");
    }
    task = taskView(inputs, await dispatch("complete_attempted", "checking_weights", "/api/llm/sovits/imports/complete", {
      task_id: task.task_id }), record.import_task_id, received);
    const deadline = ports.now() + IMPORT_WAIT;
    while (!terminal(task.state)) {
      need(["preparing", "stopping"].includes(task.state), "import_state_unknown_no_replay");
      if (ports.now() >= deadline) { context.unknown = true; throw new Error("voice_live.import_outcome_unknown_no_replay"); }
      await ports.pause(Math.min(1000, deadline - ports.now()));
      const status = await request("/api/llm/sovits/imports");
      const rows = status.tasks?.filter(row => row.task_id === record.import_task_id);
      need(rows?.length === 1, "original_import_task_missing_no_replay");
      task = taskView(inputs, rows[0], record.import_task_id, received); await persist();
    }
    record.import_state = task.state; record.remote_code = code(task.error);
    const imported = await request("/api/llm/channels");
    if (task.state !== "succeeded") {
      const afterFailure = await request("/api/settings");
      record.failed_import_previous_configuration_unchanged = isDeepStrictEqual(channelMap(imported), before)
        && isDeepStrictEqual(afterFailure.roles, rolesBefore);
      need(record.failed_import_previous_configuration_unchanged, "failed_import_changed_configuration");
      throw new Error("voice_live.private_import_failed_no_replay");
    }
    need(task.selected === true && task.voice_id === `voice-${task.task_id.slice(7)}`, "private_selection_not_confirmed");
    const voiceId = record.voice_id = task.voice_id, selected = privateVoice(imported, voiceId, referenceText);
    const expectedImport = clone(before); expectedImport[CHANNEL].options.voice = voiceId;
    need(isDeepStrictEqual(channelMap(imported), expectedImport), "import_changed_other_configuration");
    const submitted = { ...configuration(selected), original_channel_id: CHANNEL, api_key: "", enabled: true,
      options: { ...clone(selected.options), voice: voiceId, mode: "cpu_fp32", num_threads: 4 } };
    await dispatch("channel_save_attempted", "save_cpu", "/api/llm/channels", submitted);
    const configured = await request("/api/llm/channels"), expected = clone(before);
    expected[CHANNEL] = { ...before[CHANNEL], ...configuration(submitted) };
    need(isDeepStrictEqual(channelMap(configured), expected), "cpu_save_changed_other_configuration");
    privateVoice(configured, voiceId, referenceText);
    const binding = { enabled: true, channel_id: CHANNEL, model_id: MODEL };
    await dispatch("tts_save_attempted", "save_tts", "/api/settings", { roles: { tts: binding } });
    const ready = await request("/api/settings"), roles = { ...rolesBefore, tts: binding };
    need(isDeepStrictEqual(ready.roles, roles), "tts_save_changed_other_roles");
    record.configuration = { selected_private_voice: true, embedded_reference_exact: true, cpu_mode: true, threads: 4,
      tts_binding_exact: true, other_channels_and_roles_unchanged: true };
    need(record.counters.synthesis_attempted === 0, "synthesis_already_attempted_no_replay");
    const started = ports.now(); let generated;
    try { generated = await dispatch("synthesis_attempted", "synthesis", "/api/test/speech/synthesize", { text: SYNTHESIS_TEXT }); }
    finally { record.synthesis_elapsed_ms = ports.now() - started; }
    need(/^att_[a-f0-9]{32}$/.test(generated?.attachment_id ?? "") && generated.media_type === "audio"
      && ["audio/wav", "audio/x-wav"].includes(generated.mime_type) && Number.isSafeInteger(generated.size_bytes)
      && generated.size_bytes >= 44 && generated.size_bytes <= 16 * 1024 * 1024
      && generated.content_url === `/api/test/attachments/${generated.attachment_id}`, "speech_attachment_invalid");
    const bytes = await ports.download(generated);
    need(Buffer.isBuffer(bytes) && bytes.length === generated.size_bytes, "speech_attachment_size_invalid");
    const { pcm_sha256: _unusedHash, ...pcm } = installedSpeechWaveMetrics(bytes);
    record.audio = { bytes: bytes.length, ...pcm };
    const after = await request("/api/llm/channels"), finalSettings = await request("/api/settings");
    need(isDeepStrictEqual(channelMap(after), expected) && isDeepStrictEqual(finalSettings.roles, roles), "post_synthesis_configuration_changed");
    privateVoice(after, voiceId, referenceText); record.effective = effectiveReceipt(after, voiceId);
    Object.defineProperty(context, "privateVoiceBinding", {
      value: Object.freeze({ ...clone({ channels: channelMap(after), roles: finalSettings.roles }), referenceText }), enumerable: false,
    });
    record.phase = "verified";
  } catch (error) {
    failure = code(error?.message) ?? "voice_live.original_operation_or_contract_failed";
    if (["voice_live.import_receipt_invalid_no_replay", "voice_live.upload_receipt_invalid_no_replay",
      "voice_live.new_import_task_not_confirmed", "voice_live.upload_state_unconfirmed_no_replay",
      "voice_live.import_state_unknown_no_replay", "voice_live.original_import_task_missing_no_replay",
      "voice_live.private_selection_not_confirmed", "voice_live.private_native_effective_receipt_invalid"].includes(failure)) context.unknown = true;
  }
  finally {
    for (const { spec, file } of opened) {
      try { record.files.find(row => row.slot === spec.slot).unchanged = await file.unchanged();
        if (!record.files.find(row => row.slot === spec.slot).unchanged) failure ??= "voice_live.fixed_input_metadata_changed"; }
      catch { failure ??= "voice_live.input_metadata_unconfirmed"; }
      try { await file.close(); } catch { failure ??= "voice_live.input_close_unconfirmed"; }
    }
  }
  if (failure) { context.ownerHold = true; record.status = context.unknown ? "HOLD_unknown_no_replay" : "failed_no_replay";
    record.code = failure; context.report.status = "HOLD"; }
  else record.status = "passed";
  try { await persist(); } catch { context.unknown = true; context.ownerHold = true; throw new Error("voice_live.receipt_write_failed_no_replay"); }
  if (failure) throw new Error(failure);
  return record;
}

export async function runPrivateVoiceReuse(context, ports = null) {
  ownerScope(context);
  const first = context.report.private_voice;
  need(first?.status === "passed" && first.phase === "verified" && first.counters?.synthesis_attempted === 1
    && first.configuration?.other_channels_and_roles_unchanged === true && typeof context.privateVoiceBinding?.referenceText === "string"
    && first.effective?.request_index === 1 && first.effective.engine_loads === 1 && first.effective.engine_reused === false,
    "first_synthesis_receipt_required");
  need(!context.privateVoiceReuseAttempted && !context.report.private_voice_reuse
    && (context.report.stages ?? []).filter(row => row.stage === "private-voice-reuse").length <= 1, "reuse_already_attempted_no_replay");
  context.privateVoiceReuseAttempted = true;
  const { channels, roles, referenceText } = context.privateVoiceBinding;
  const originalConfiguration = { channels, roles };
  const record = context.report.private_voice_reuse = { status: "started", phase: "owner_preflight", synthesis_attempted: 0,
    import_attempted: 0, prewarm_calls: 0, external_model_calls: 0, original_voice_id: first.voice_id };
  ports ??= standardPorts(context);
  let failure = null;
  const request = async (path, body) => {
    need((body === undefined ? READS : new Set(["/api/test/speech/synthesize"])).has(path) && (body === undefined || known(context)), "owner_operation_not_safe");
    try { return await ports.front(path, body); }
    catch (error) {
      const rejected = error?.httpObservation?.outcome === "rejected";
      record.remote_code = code(error?.httpObservation?.code);
      if (!rejected) { context.unknown = true; context.report.status = "HOLD"; }
      throw new Error(rejected ? "voice_live.owner_request_rejected_no_replay" : "voice_live.owner_transport_unknown_no_replay");
    }
  };
  try {
    await ports.scope();
    try { await ports.claim("voice-reuse.claim"); } catch { throw new Error("voice_live.reuse_claim_unconfirmed_no_replay"); }
    await context.persist();
    const auth = await ports.call("identity_auth_status", "identity.auth_status", {});
    need(auth.phase === "authenticated" && auth.session_kind === "formal_device"
      && ["person_id", "device_id", "personal_workspace_id"].every(key => auth[key] === context.report.identity[key]), "owner_changed");
    const location = await ports.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
    need(samePath(location.data_root, context.paths.data) && samePath(location.program_root, context.paths.installation)
      && location.release?.build_id === context.report.native_location.build_id, "native_scope_changed");
    const before = await request("/api/llm/channels"), settings = await request("/api/settings");
    need(isDeepStrictEqual({ channels: channelMap(before), roles: settings.roles }, originalConfiguration),
      "reuse_configuration_changed");
    privateVoice(before, first.voice_id, referenceText);
    const prior = effectiveReceipt(before, first.voice_id);
    need(prior.worker_pid === first.effective.worker_pid && !before.runtime.channels[CHANNEL].inference_running,
      "reuse_original_worker_changed_or_busy");
    record.phase = "second_synthesis_dispatched"; record.synthesis_attempted = 1; await context.persist();
    const started = ports.now(); let generated;
    try { generated = await request("/api/test/speech/synthesize", { text: SYNTHESIS_TEXT }); }
    finally { record.synthesis_elapsed_ms = ports.now() - started; }
    need(/^att_[a-f0-9]{32}$/.test(generated?.attachment_id ?? "") && generated.media_type === "audio"
      && ["audio/wav", "audio/x-wav"].includes(generated.mime_type) && Number.isSafeInteger(generated.size_bytes)
      && generated.size_bytes >= 44 && generated.size_bytes <= 16 * 1024 * 1024
      && generated.content_url === `/api/test/attachments/${generated.attachment_id}`, "speech_attachment_invalid");
    const bytes = await ports.download(generated);
    need(Buffer.isBuffer(bytes) && bytes.length === generated.size_bytes, "speech_attachment_size_invalid");
    const { pcm_sha256: _unusedHash, ...pcm } = installedSpeechWaveMetrics(bytes);
    record.audio = { bytes: bytes.length, ...pcm };
    const after = await request("/api/llm/channels"), finalSettings = await request("/api/settings");
    need(isDeepStrictEqual({ channels: channelMap(after), roles: finalSettings.roles }, originalConfiguration),
      "reuse_post_synthesis_configuration_changed");
    privateVoice(after, first.voice_id, referenceText);
    record.effective = effectiveReceipt(after, first.voice_id, 2);
    need(record.effective.worker_pid === first.effective.worker_pid, "reuse_worker_changed");
    record.same_worker_confirmed = true; record.phase = "verified";
  } catch (error) { failure = code(error?.message) ?? "voice_live.original_reuse_or_contract_failed"; }
  if (failure) {
    context.ownerHold = true; record.status = context.unknown ? "HOLD_unknown_no_replay" : "failed_no_replay";
    record.code = failure; context.report.status = "HOLD";
  } else record.status = "passed";
  try { await context.persist(); } catch { context.unknown = true; context.ownerHold = true; throw new Error("voice_live.receipt_write_failed_no_replay"); }
  if (failure) throw new Error(failure);
  return record;
}
