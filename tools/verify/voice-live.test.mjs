import assert from "node:assert/strict";
import { mkdtemp, rm, rmdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { description, runStage as runCallerStage } from "./isolated-live-acceptance-20261104.mjs";
import { runPrivateVoice as runConfiguredPrivateVoice, runPrivateVoiceReuse } from "./voice-live.mjs";
import { loadVoiceTestConfig, VOICE_TEST_CONFIG_ENV, waitForOwnerFrontend } from "./internal-release-owner-readback.mjs";

const WORKSPACE = fileURLToPath(new URL("../../", import.meta.url));
const CHANNEL = "gpt_sovits_minimal", MODEL = "gpt_sovits_minimal_v2proplus";
const TRANSCRIPT = "Synthetic private voice fixture transcript.";
const VOICE_INPUTS = [
  { slot: "gpt", name: "fixture.ckpt", bytes: 2 * 1024 ** 2 + 17 },
  { slot: "sovits", name: "fixture.pth", bytes: 3 * 1024 ** 2 + 19 },
  { slot: "reference", name: "fixture.wav", bytes: 52 },
].map(row => ({ ...row, path: join(WORKSPACE, ".validation", "fixture-input", row.name) }));
const VOICE_CONFIG = { schema_version: 1, reference_text: TRANSCRIPT, inputs: VOICE_INPUTS };
let voiceConfigDir, voiceConfigPath, voiceEnv;
before(async () => {
  voiceConfigDir = await mkdtemp(join(tmpdir(), "yc-voice-"));
  voiceConfigPath = join(voiceConfigDir, "voice.json");
  await writeFile(voiceConfigPath, JSON.stringify(VOICE_CONFIG), { flag: "wx" });
  voiceEnv = { [VOICE_TEST_CONFIG_ENV]: voiceConfigPath };
});
after(async () => {
  if (voiceConfigPath) await rm(voiceConfigPath, { force: true });
  if (voiceConfigDir) await rmdir(voiceConfigDir);
});
const runPrivateVoice = (context, ports) => runConfiguredPrivateVoice(context, ports, { env: voiceEnv });
const runStage = (context, command, options = {}) => runCallerStage(context, command, { privateVoiceEnv: voiceEnv, ...options });
const TASK = `import-${"b".repeat(32)}`, VOICE = `voice-${"b".repeat(32)}`;
const clone = value => structuredClone(value);
const encoded = new Map();
const content = bytes => { if (!encoded.has(bytes)) encoded.set(bytes, Buffer.alloc(bytes, 7).toString("base64")); return encoded.get(bytes); };

function wave({ silent = false, rate = 32000 } = {}) {
  const bytes = Buffer.alloc(52);
  bytes.write("RIFF"); bytes.writeUInt32LE(bytes.length - 8, 4); bytes.write("WAVEfmt ", 8);
  bytes.writeUInt32LE(16, 16); bytes.writeUInt16LE(1, 20); bytes.writeUInt16LE(1, 22);
  bytes.writeUInt32LE(rate, 24); bytes.writeUInt32LE(rate * 2, 28); bytes.writeUInt16LE(2, 32); bytes.writeUInt16LE(16, 34);
  bytes.write("data", 36); bytes.writeUInt32LE(8, 40);
  if (!silent) bytes.writeInt16LE(17, 44);
  return bytes;
}

function fixture(options = {}) {
  const root = join(WORKSPACE, ".validation/beichen-live-20261104-voice-test");
  const identity = { person_id: "a".repeat(64), device_id: "c".repeat(32), personal_workspace_id: "d".repeat(32), session_kind: "formal_device" };
  const context = { paths: { root, data: join(root, "data"), installation: join(WORKSPACE, "build/voice-test") },
    report: { kind: "isolated_live_acceptance_20261104", initial_data_empty: true, identity, stages: [], tasks: [],
      native_location: { build_id: "e".repeat(64) } }, secrets: new Set(["fixture-secret"]), closed: false, unknown: false,
    ownerHold: false, paidHold: false, owned: { row: { pid: 17 } }, persist: async () => {} };
  let task = null, now = 0, polls = 0;
  const calls = [], reads = [], closed = [], saved = [], effects = { claim: 0, sources: 0, synthesis: 0, downloads: 0 };
  const primary = { channel_id: "existing-primary", enabled: true, provider_id: "openai", adapter: "openai", channel_role: "chat",
    base_url: "https://not-contacted.invalid", auth_kind: "bearer", api_key_present: true, max_concurrent: 1,
    headers: { Authorization: "fixture-secret" }, options: {},
    models: [{ model_id: "existing-chat", provider_model: "existing-chat", operations: ["chat"], capabilities: [], default_parameters: {} }] };
  const native = { channel_id: CHANNEL, provider_id: "local", adapter: CHANNEL, channel_role: "tts", enabled: false,
    base_url: "", auth_kind: "none", api_key_present: false, credential_ref_present: false, max_concurrent: 1, headers: {},
    models: [{ model_id: MODEL, provider_model: MODEL, operations: ["text_to_speech"], capabilities: [], default_parameters: {} }],
    options: { voice: "official-base", mode: "gpu_fp16", num_threads: 2, speed: 1.1,
      references: { "official-base": { audio: "old.wav", text: "UNRELATED-OLD-REFERENCE", language: "en" } } },
    local_runtime_binary_modes: ["cpu_fp32"], local_voice_catalog: [
      { voice_id: "licenses", label: "licenses", status: "needs_preparation", modes: [] },
      { voice_id: "official-base", status: "not_verified" }] };
  const catalog = { channels: [primary, native], runtime: { channels: { [CHANNEL]: { status: "disabled" } } } };
  const settings = { selected_route_valid: true, roles: {
    primary_chat: { enabled: true, channel_id: primary.channel_id, model_id: primary.models[0].model_id },
    tts: { enabled: false, channel_id: "old-tts", model_id: "old-voice" }, stt: null, vision: null, embedding: null, rerank: null } };
  const original = clone({ catalog, settings });
  const availability = () => ({ tasks: task ? [clone(task)] : [], recovery_required: false,
    capabilities: { native_pair: { available: true }, chunk_bytes: 1024 * 1024, max_weight_bytes: 1024 ** 3, max_reference_bytes: 8 * 1024 ** 2 } });
  const receipt = () => ({ status: "ready", verified_inference: true, voice: VOICE, mode: "cpu_fp32", effective: {
    ok: true, voice: VOICE, backend: "minimal_native", effective_mode: "cpu_fp32", effective_options: { mode: "cpu_fp32", num_threads: 4 },
    torch_version: "2.10.0+cpu", torch_num_threads: 4, detected_precision: "float32", engine_loads: 1, request_index: effects.synthesis,
    engine_reused: effects.synthesis > 1, worker_pid: 321, sessions: [{ graph: "g2pW.onnx", providers: ["CPUExecutionProvider"],
      intra_op_num_threads: 4, inter_op_num_threads: 1, completed_runs: 1, request_runs: 1, cuda_requested: false, fallback_disabled: true }] } });
  const reject = (code = "model.native_weights_rejected") => Object.assign(new Error("do-not-persist private paths, secret or bytes"),
    { httpObservation: { outcome: "rejected", http_status: 409, code } });
  const ports = {
    scope: async () => {},
    claim: async () => { effects.claim++; if (options.claimExists) throw new Error("EEXIST"); },
    call: async (ipcName, command, payload = {}) => {
      calls.push({ ipcName, command, payload: clone(payload) });
      if (command === "identity.auth_status") {
        assert.equal(ipcName, "identity_auth_status"); assert.deepEqual(payload, {});
        return { ...identity, phase: "authenticated", ...(options.changedOwner ? { person_id: "f".repeat(64) } : {}) };
      }
      if (command === "desktop.version_maintenance") {
        assert.equal(ipcName, "desktop_version_maintenance"); assert.deepEqual(payload, { operation: "status" });
        return { data_root: context.paths.data, program_root: context.paths.installation,
          release: { build_id: options.changedBuild ? "f".repeat(64) : context.report.native_location.build_id } };
      }
      throw new Error("unexpected native command");
    },
    openInput: async slot => {
      effects.sources++; const spec = VOICE_INPUTS.find(row => row.slot === slot);
      if (options.inputUnavailable === slot) throw new Error("private-original-path");
      return { bytes: spec.bytes,
        chunk: async (offset, amount) => { reads.push({ slot, offset, amount }); return content(amount); },
        unchanged: async () => options.changedInput !== slot,
        close: async () => { closed.push(slot); } };
    },
    now: () => now,
    pause: async ms => { now += ms; },
    download: async () => { effects.downloads++; return options.badPcm ? wave({ silent: true }) : wave(); },
    front: async (path, body) => {
      calls.push({ path, ...(body === undefined ? {} : { body }) });
      if (options.transportAt === path && body !== undefined) throw new Error("transport with fixture-secret");
      if (options.rejectAt === path && body !== undefined) throw reject();
      if (path === "/api/llm/channels") {
        if (body !== undefined) {
          assert.equal(body.channel_id, CHANNEL); assert.equal(body.original_channel_id, CHANNEL); assert.equal(body.api_key, "");
          assert.equal(body.options.voice, VOICE); assert.equal(body.options.mode, "cpu_fp32"); assert.equal(body.options.num_threads, 4);
          for (const key of ["channel_id", "provider_id", "adapter", "channel_role", "enabled", "base_url", "auth_kind", "max_concurrent", "headers", "models", "options"])
            if (Object.hasOwn(body, key)) native[key] = clone(body[key]);
        }
        const result = clone(catalog);
        if (effects.synthesis) {
          const effective = result.runtime.channels[CHANNEL].effective;
          if (options.wrongEffective) effective.voice = "official-base";
          if (options.missingNativeSessions) delete effective.sessions;
          if (options.gpuFrontendSession) effective.sessions[0] = { ...effective.sessions[0], cuda_requested: true, providers: ["CUDAExecutionProvider"] };
          if (effects.synthesis > 1 && options.reloadOnReuse) effective.engine_loads = 2;
          if (effects.synthesis > 1 && options.workerChangedOnReuse) effective.worker_pid = 999;
        }
        return result;
      }
      if (path === "/api/settings") {
        if (body !== undefined) { assert.deepEqual(Object.keys(body), ["roles"]); assert.deepEqual(Object.keys(body.roles), ["tts"]);
          settings.roles.tts = clone(body.roles.tts); }
        return clone(settings);
      }
      if (path === "/api/llm/sovits/imports" && body === undefined) {
        if (task?.state === "preparing") {
          polls++;
          if (!options.neverTerminal) {
            task.state = options.importFailed ? "failed" : "succeeded";
            if (options.importFailed) task.error = "model.native_weights_rejected";
            else {
              task.selected = true; task.voice_id = VOICE; native.options.voice = VOICE;
              native.local_voice_catalog.push({ voice_id: VOICE, status: "not_verified", weights: { gpt: "GPT.ckpt", sovits: "SoVITS.pth" },
                reference: { audio: "reference.wav", text: options.wrongReference ? "WRONG" : TRANSCRIPT, language: "zh" }, reference_status: "embedded" });
            }
          }
        }
        return availability();
      }
      if (path === "/api/llm/sovits/imports") {
        assert.equal(body.kind, "native_pair"); assert.equal(body.channel_id, CHANNEL);
        assert.deepEqual(body.reference, { text: TRANSCRIPT, language: "zh" });
        assert.deepEqual(body.files, VOICE_INPUTS.map(row => ({ slot: row.slot, file_name: row.name, size_bytes: row.bytes })));
        task = { task_id: TASK, kind: "native_pair", state: "uploading", selected: false, voice_id: null, inference_verified: false,
          files: body.files.map(row => ({ ...row, received_bytes: 0 })) };
        return clone(task);
      }
      if (path === "/api/llm/sovits/imports/chunk") {
        assert.equal(body.task_id, TASK); const row = task.files.find(row => row.slot === body.slot);
        assert.equal(body.offset, row.received_bytes);
        const amount = Math.min(1024 * 1024, row.size_bytes - row.received_bytes);
        assert.equal(body.content_base64.length, 4 * Math.ceil(amount / 3));
        row.received_bytes += amount;
        const result = clone(task); if (options.wrongChunkAck) result.files.find(item => item.slot === body.slot).received_bytes--;
        return result;
      }
      if (path === "/api/llm/sovits/imports/complete") {
        assert.deepEqual(body, { task_id: TASK }); assert.ok(task.files.every(row => row.received_bytes === row.size_bytes));
        task.state = "preparing"; return clone(task);
      }
      if (path === "/api/test/speech/synthesize") {
        effects.synthesis++; assert.deepEqual(body, { text: "\u4f60\u597d\u3002" }); now += 50000;
        catalog.runtime.channels[CHANNEL] = receipt();
        const attachment = `att_${"a".repeat(32)}`;
        return { attachment_id: attachment, media_type: "audio", mime_type: "audio/wav", file_name: "s.wav", size_bytes: 52,
          content_url: options.escapingAttachment ? "https://not-contacted.invalid/audio" : `/api/test/attachments/${attachment}` };
      }
      throw new Error("unexpected owner route");
    },
  };
  context.persist = async () => { saved.push(JSON.stringify(context.report)); };
  return { context, ports, calls, reads, closed, saved, effects, catalog, settings, original, get polls() { return polls; } };
}

test("stage is opt-in and uses one native import plus one private CPU synthesis without secrets or source dumps", async () => {
  assert.ok(description().stages.includes("private-voice"));
  assert.equal(description().private_voice.test_config_env, VOICE_TEST_CONFIG_ENV);
  const f = fixture(), front = f.ports.front;
  f.ports.front = async (path, body) => {
    if (body !== undefined) {
      const counter = { "/api/llm/sovits/imports": "import_begin_attempted", "/api/llm/sovits/imports/chunk": "chunks_attempted",
        "/api/llm/sovits/imports/complete": "complete_attempted", "/api/llm/channels": "channel_save_attempted",
        "/api/settings": "tts_save_attempted", "/api/test/speech/synthesize": "synthesis_attempted" }[path];
      assert.ok(JSON.parse(f.saved.at(-1)).private_voice.counters[counter] > 0, "persist intent before each standard write");
    }
    return front(path, body);
  };
  const result = await runStage(f.context, { stage: "private-voice" }, { privateVoicePorts: f.ports });
  assert.equal(result.outcome, "succeeded"); assert.equal(f.context.report.status, "private-voice_completed_ready");
  assert.deepEqual(f.calls.filter(row => row.command), [
    { ipcName: "identity_auth_status", command: "identity.auth_status", payload: {} },
    { ipcName: "desktop_version_maintenance", command: "desktop.version_maintenance", payload: { operation: "status" } },
  ]);
  const receipt = result.result;
  assert.equal(receipt.status, "passed"); assert.equal(receipt.voice_id, VOICE);
  assert.deepEqual(receipt.preflight.existing_voice_catalog, [
    { voice_id: "licenses", status: "needs_preparation" }, { voice_id: "official-base", status: "not_verified" },
  ]);
  assert.deepEqual(f.catalog.channels[1].local_voice_catalog.slice(0, 2), f.original.catalog.channels[1].local_voice_catalog);
  assert.deepEqual(receipt.counters, { import_begin_attempted: 1, chunks_attempted: 8, chunks_accepted: 8,
    complete_attempted: 1, channel_save_attempted: 1, tts_save_attempted: 1, synthesis_attempted: 1, prewarm_calls: 0, external_model_calls: 0 });
  assert.equal(receipt.audio.channels, 1); assert.equal(receipt.audio.sample_rate, 32000); assert.equal(receipt.audio.bits_per_sample, 16);
  assert.equal(receipt.audio.nonzero_samples, 1); assert.equal(receipt.effective.backend, "minimal_native");
  assert.equal(receipt.effective.request_index, 1); assert.equal(receipt.effective.engine_reused, false);
  assert.ok(receipt.files.every(row => row.unchanged && row.bytes === row.uploaded_bytes));
  assert.deepEqual(f.closed, ["gpt", "sovits", "reference"]);
  assert.deepEqual(f.catalog.channels[0], f.original.catalog.channels[0]);
  assert.deepEqual(f.catalog.channels[1].options.references, f.original.catalog.channels[1].options.references);
  assert.deepEqual(f.settings.roles.primary_chat, f.original.settings.roles.primary_chat);
  assert.equal(f.catalog.channels[1].local_voice_catalog.find(row => row.voice_id === VOICE).status, "not_verified");
  assert.equal(f.catalog.runtime.channels[CHANNEL].status, "ready");
  const logged = f.saved.join("\n");
  for (const secret of ["fixture-secret", TRANSCRIPT, "UNRELATED-OLD-REFERENCE", VOICE_INPUTS[0].path, content(VOICE_INPUTS[2].bytes)]) assert.ok(!logged.includes(secret));
  assert.equal(receipt.weight_hashes_recomputed, false);
  assert.equal(f.calls.filter(row => row.path?.includes("synthesize")).length, 1);
  assert.equal(f.calls.some(row => row.path?.includes("providers") || row.command?.includes("conversation")), false);
  const attempts = f.calls.length;
  await assert.rejects(runPrivateVoice(f.context, f.ports), /already_attempted_no_replay/);
  assert.equal(f.calls.length, attempts);
});

test("missing explicit voice config does not claim the private stage or reach native ports", async () => {
  const f = fixture();
  const result = await runStage(f.context, { stage: "private-voice" }, { privateVoicePorts: f.ports, privateVoiceEnv: {} });
  assert.equal(result.outcome, "failed");
  assert.equal(result.code, "owner_readback.voice_test_config_missing");
  assert.equal(f.effects.claim, 0); assert.equal(f.effects.sources, 0); assert.deepEqual(f.calls, []);
  assert.equal(f.context.report.private_voice, undefined);
});

test("the private voice config is bounded, explicit, and requires the pair only for pair import", async (t) => {
  const path = join(voiceConfigDir, "negative.json");
  t.after(() => rm(path, { force: true }));
  const env = { [VOICE_TEST_CONFIG_ENV]: path };
  await assert.rejects(loadVoiceTestConfig({ [VOICE_TEST_CONFIG_ENV]: "relative.json" }), /voice_test_config_path_invalid/);
  await writeFile(path, JSON.stringify({ ...VOICE_CONFIG, inputs: [VOICE_INPUTS[2]] }));
  const cpu = await loadVoiceTestConfig(env);
  assert.deepEqual(cpu.reference, VOICE_INPUTS[2]); assert.equal(cpu.referenceText, TRANSCRIPT);
  await assert.rejects(loadVoiceTestConfig(env, { requirePair: true }), /voice_test_config_private_pair_required/);
  for (const inputs of [
    [VOICE_INPUTS[0], VOICE_INPUTS[0], VOICE_INPUTS[2]],
    [{ ...VOICE_INPUTS[0], name: "other.ckpt" }, ...VOICE_INPUTS.slice(1)],
    [{ ...VOICE_INPUTS[0], bytes: 1024 ** 3 + 1 }, ...VOICE_INPUTS.slice(1)],
  ]) {
    await writeFile(path, JSON.stringify({ ...VOICE_CONFIG, inputs }));
    await assert.rejects(loadVoiceTestConfig(env), /voice_test_config_invalid/);
  }
  await writeFile(path, "invalid JSON with synthetic input text");
  await assert.rejects(loadVoiceTestConfig(env), error => error.message === "owner_readback.voice_test_config_invalid");
  await writeFile(path, Buffer.alloc(32 * 1024 + 1));
  await assert.rejects(loadVoiceTestConfig(env), /voice_test_config_unreadable/);
});

test("loading private voice config cannot open a second concurrent attempt", async () => {
  const f = fixture();
  const first = runPrivateVoice(f.context, f.ports);
  await assert.rejects(runPrivateVoice(f.context, f.ports), /already_attempted_no_replay/);
  assert.equal((await first).status, "passed");
  assert.equal(f.effects.claim, 1); assert.equal(f.effects.synthesis, 1);
});

test("one explicit second CPU synthesis confirms the same worker and engine without reimport or prewarm", async () => {
  assert.ok(description().stages.includes("private-voice-reuse"));
  const f = fixture(); await runPrivateVoice(f.context, f.ports);
  const importWrites = f.calls.filter(row => row.path?.startsWith("/api/llm/sovits/imports") && row.body !== undefined).length;
  const configurationWrites = f.calls.filter(row => ["/api/llm/channels", "/api/settings"].includes(row.path) && row.body !== undefined).length;
  const result = await runStage(f.context, { stage: "private-voice-reuse" }, { privateVoicePorts: f.ports, privateVoiceEnv: {} });
  assert.equal(result.outcome, "succeeded"); assert.equal(result.result.status, "passed");
  assert.deepEqual(result.result.effective, { backend: "minimal_native", mode: "cpu_fp32", torch_version: "2.10.0+cpu", precision: "float32",
    engine_loads: 1, request_index: 2, engine_reused: true, worker_pid: 321 });
  assert.equal(result.result.same_worker_confirmed, true); assert.equal(result.result.import_attempted, 0);
  assert.equal(result.result.prewarm_calls, 0); assert.equal(result.result.external_model_calls, 0);
  assert.equal(f.effects.synthesis, 2); assert.equal(f.effects.sources, 3); assert.equal(f.effects.downloads, 2);
  assert.equal(f.calls.filter(row => row.path?.startsWith("/api/llm/sovits/imports") && row.body !== undefined).length, importWrites);
  assert.equal(f.calls.filter(row => ["/api/llm/channels", "/api/settings"].includes(row.path) && row.body !== undefined).length, configurationWrites);
  assert.equal(Object.keys(f.context).includes("privateVoiceBinding"), false);
  assert.equal(f.saved.some(text => text.includes("fixture-secret")), false);
  const attempts = f.calls.length;
  await assert.rejects(runPrivateVoiceReuse(f.context, f.ports), /reuse_already_attempted_no_replay/);
  assert.equal(f.calls.length, attempts);
});

test("known external-provider failure does not block settled independent local speech", async () => {
  const f = fixture(); f.context.paidHold = true;
  f.context.report.tasks = [{ stage: "terminal_acknowledged", acknowledged: true, terminal: "failed" }];
  assert.equal((await runPrivateVoice(f.context, f.ports)).status, "passed");
  assert.equal((await runPrivateVoiceReuse(f.context, f.ports)).status, "passed");
  assert.equal(f.context.paidHold, true); assert.equal(f.context.unknown, false); assert.equal(f.effects.synthesis, 2);
});

test("reuse requires this context's first success and rejects unknown, held or unsettled work before any call", async () => {
  for (const changed of ["first_missing", "unknown", "owner_hold", "unsettled", "binding_missing"]) {
    const f = fixture();
    if (changed !== "first_missing") await runPrivateVoice(f.context, f.ports);
    if (changed === "unknown") f.context.unknown = true;
    if (changed === "owner_hold") f.context.ownerHold = true;
    if (changed === "unsettled") f.context.report.tasks = [{ stage: "accepted" }];
    if (changed === "binding_missing") f.context.report.private_voice.configuration.other_channels_and_roles_unchanged = false;
    const calls = f.calls.length;
    await assert.rejects(runPrivateVoiceReuse(f.context, f.ports));
    assert.equal(f.calls.length, calls);
  }
});

test("reuse checks original configuration and worker counters and never redispatches an unknown second synthesis", async () => {
  for (const changed of ["configuration", "transport", "reload", "worker"]) {
    const f = fixture({ reloadOnReuse: changed === "reload", workerChangedOnReuse: changed === "worker" });
    await runPrivateVoice(f.context, f.ports);
    if (changed === "configuration") f.settings.roles.vision = { enabled: true, channel_id: "changed", model_id: "changed" };
    if (changed === "transport") {
      const front = f.ports.front;
      f.ports.front = async (path, body) => { if (path === "/api/test/speech/synthesize") throw new Error("unknown fixture-secret"); return front(path, body); };
    }
    await assert.rejects(runPrivateVoiceReuse(f.context, f.ports));
    const record = f.context.report.private_voice_reuse;
    assert.equal(record.synthesis_attempted, changed === "configuration" ? 0 : 1);
    assert.equal(record.same_worker_confirmed, undefined); assert.equal(f.context.ownerHold, true);
    if (changed === "transport") assert.equal(f.context.unknown, true);
    const attempts = f.calls.length;
    await assert.rejects(runPrivateVoiceReuse(f.context, f.ports));
    assert.equal(f.calls.length, attempts);
    assert.equal(f.saved.some(text => text.includes("fixture-secret")), false);
  }
});

test("existing frontend readiness supplies the real Tauri identifier and exact semantic payload", async () => {
  const calls = [], context = { report: { commands: [] }, call: async (...args) => {
    calls.push(args); return { url: `http://127.0.0.1:1234/#access_token=${"a".repeat(64)}` };
  } };
  const result = await waitForOwnerFrontend(context);
  assert.ok(result.url.startsWith("http://127.0.0.1:"));
  assert.deepEqual(calls, [
    ["beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false }],
  ]);
});

test("extended Windows native Data and program roots reach the standard importer", { skip: process.platform !== "win32" }, async () => {
  const f = fixture(), call = f.ports.call;
  f.ports.call = async (...args) => {
    const value = await call(...args);
    if (args[1] !== "desktop.version_maintenance") return value;
    const result = { ...value, data_root: "\\\\?\\" + value.data_root, program_root: "\\\\?\\" + value.program_root };
    assert.ok(result.data_root.startsWith("\\\\?\\")); assert.ok(result.program_root.startsWith("\\\\?\\"));
    return result;
  };
  const result = await runPrivateVoice(f.context, f.ports);
  assert.equal(result.status, "passed"); assert.equal(result.counters.import_begin_attempted, 1);
  assert.ok(f.calls.some(row => row.path === "/api/llm/sovits/imports" && row.body?.kind === "native_pair"));
  assert.equal(result.counters.synthesis_attempted, 1);
});

test("extended syntax never hides a different native Data or program root", { skip: process.platform !== "win32" }, async () => {
  for (const field of ["data_root", "program_root"]) {
    const f = fixture(), call = f.ports.call;
    f.ports.call = async (...args) => {
      const value = await call(...args);
      return args[1] === "desktop.version_maintenance" ? { ...value, [field]: "\\\\?\\" + join(WORKSPACE, "other") } : value;
    };
    await assert.rejects(runPrivateVoice(f.context, f.ports), /native_scope_changed/);
    assert.equal(f.effects.sources, 0);
    assert.equal(f.calls.some(row => row.path === "/api/llm/sovits/imports"), false);
  }
});

test("unsafe contexts and a formal Data path cannot even claim or open fixed inputs", async () => {
  for (const change of [f => { f.context.unknown = true; }, f => { f.context.ownerHold = true; },
    f => { f.context.closed = true; }, f => { f.context.report.initial_data_empty = false; },
    f => { f.context.peer = { exitRequested: true }; },
    f => { f.context.paths.data = join(WORKSPACE, "Data"); }, f => { f.context.report.tasks = [{ stage: "accepted" }]; }]) {
    const f = fixture(); change(f);
    await assert.rejects(runPrivateVoice(f.context, f.ports));
    assert.equal(f.effects.claim, 0); assert.equal(f.effects.sources, 0); assert.equal(f.calls.length, 0);
  }
});

test("missing fresh primary, changed identity/build or prior claim refuse before original-file reads", async () => {
  for (const options of [{ changedOwner: true }, { changedBuild: true }, { unknownBuild: true }, { claimExists: true }, { missingPrimary: true }]) {
    const f = fixture(options);
    if (options.unknownBuild) f.context.report.native_location.build_id = null;
    if (options.missingPrimary) { f.settings.roles.primary_chat = null; f.settings.selected_route_valid = false; }
    await assert.rejects(runPrivateVoice(f.context, f.ports));
    assert.equal(f.effects.sources, 0); assert.equal(f.reads.length, 0);
    assert.equal(f.calls.filter(row => row.body !== undefined).length, 0);
    assert.equal(f.context.ownerHold, true);
  }
});

test("private stage rejects path overrides before reaching any live port", async () => {
  const f = fixture();
  await assert.rejects(runStage(f.context, { stage: "private-voice", gpt_path: "elsewhere" }, { privateVoicePorts: f.ports }), /stdin_command_fields_invalid/);
  assert.equal(f.effects.sources, 0); assert.equal(f.calls.length, 0);
});

test("unrelated bundled catalog rows do not relax importer capabilities, tasks or recovery guards", async () => {
  for (const change of [value => { value.capabilities.chunk_bytes = 524288; },
    value => { value.recovery_required = true; }, value => { value.tasks.push({ state: "uploading" }); }]) {
    const f = fixture(), front = f.ports.front;
    f.ports.front = async (path, body) => {
      const result = await front(path, body);
      if (path === "/api/llm/sovits/imports" && body === undefined) change(result);
      return result;
    };
    await assert.rejects(runPrivateVoice(f.context, f.ports), /fresh_importer_not_ready/);
    assert.equal(f.effects.sources, 0); assert.equal(f.effects.synthesis, 0);
    assert.equal(f.calls.filter(row => row.body !== undefined).length, 0);
    assert.deepEqual(f.catalog.channels, f.original.catalog.channels);
    assert.deepEqual(f.settings, f.original.settings);
  }
});

test("input read failures and metadata changes never publish or synthesize", async () => {
  for (const options of [{ inputUnavailable: "sovits" }, { changedInput: "gpt" }]) {
    const f = fixture(options);
    await assert.rejects(runPrivateVoice(f.context, f.ports), /fixed_input/);
    assert.equal(f.effects.synthesis, 0);
    assert.equal(f.calls.filter(row => row.path?.endsWith("/complete") && row.body).length, 0);
    assert.ok(f.closed.includes("gpt"));
  }
});

test("unknown import/chunk/complete/configuration/synthesis writes are consumed once and never replayed", async () => {
  for (const path of ["/api/llm/sovits/imports", "/api/llm/sovits/imports/chunk", "/api/llm/sovits/imports/complete",
    "/api/llm/channels", "/api/settings", "/api/test/speech/synthesize"]) {
    const f = fixture({ transportAt: path });
    await assert.rejects(runPrivateVoice(f.context, f.ports), /owner_transport_unknown_no_replay/);
    assert.equal(f.context.unknown, true); assert.equal(f.context.ownerHold, true);
    const writes = f.calls.filter(row => row.body !== undefined).length;
    assert.equal(f.calls.filter(row => row.path === path && row.body !== undefined).length, 1);
    await assert.rejects(runPrivateVoice(f.context, f.ports));
    assert.equal(f.calls.filter(row => row.body !== undefined).length, writes);
    assert.ok(f.closed.length === 3);
    assert.ok(!JSON.stringify(f.context.report).includes("fixture-secret"));
  }
});

test("known rejected native weights retain the previous selection and configuration, without a CPU save or synthesis", async () => {
  const f = fixture({ importFailed: true });
  await assert.rejects(runPrivateVoice(f.context, f.ports), /private_import_failed_no_replay/);
  assert.equal(f.context.unknown, false);
  assert.equal(f.context.report.private_voice.remote_code, "model.native_weights_rejected");
  assert.equal(f.context.report.private_voice.failed_import_previous_configuration_unchanged, true);
  assert.deepEqual(f.catalog.channels, f.original.catalog.channels);
  assert.deepEqual(f.settings, f.original.settings);
  assert.equal(f.effects.synthesis, 0);
  assert.equal(f.calls.filter(row => ["/api/llm/channels", "/api/settings"].includes(row.path) && row.body).length, 0);
});

test("a mismatched chunk acknowledgement and a bounded unknown import cannot become an accepted import", async () => {
  for (const options of [{ wrongChunkAck: true }, { neverTerminal: true }]) {
    const f = fixture(options);
    await assert.rejects(runPrivateVoice(f.context, f.ports), /no_replay/);
    assert.equal(f.context.unknown, true); assert.equal(f.effects.synthesis, 0);
    assert.ok(f.polls <= 180); assert.ok(f.closed.length === 3);
  }
});

test("reference, attachment, PCM, private voice and native auxiliary-session mismatches never claim private synthesis", async () => {
  for (const options of [{ wrongReference: true }, { escapingAttachment: true }, { badPcm: true }, { wrongEffective: true },
    { missingNativeSessions: true }, { gpuFrontendSession: true }]) {
    const f = fixture(options);
    await assert.rejects(runPrivateVoice(f.context, f.ports));
    assert.notEqual(f.context.report.private_voice.status, "passed");
    assert.equal(f.context.ownerHold, true);
    assert.ok(f.context.report.private_voice.counters.synthesis_attempted <= 1);
    if (options.wrongReference) assert.equal(f.effects.synthesis, 0);
    if (options.escapingAttachment) assert.equal(f.effects.downloads, 0);
  }
});

test("unrelated channels, credential-presence flags and roles cannot be silently changed by the acceptance flow", async () => {
  for (const mutation of ["channel", "credential", "role"]) {
    const f = fixture(), front = f.ports.front;
    f.ports.front = async (path, body) => {
      const result = await front(path, body);
      if (path === "/api/llm/channels" && body !== undefined && mutation !== "role") {
        if (mutation === "channel") f.catalog.channels[0].options = { changed: true };
        else f.catalog.channels[0].api_key_present = false;
      }
      if (path === "/api/settings" && body !== undefined && mutation === "role") f.settings.roles.stt = { enabled: true };
      return result;
    };
    await assert.rejects(runPrivateVoice(f.context, f.ports), /changed_other/);
    assert.equal(f.effects.synthesis, 0); assert.equal(f.context.ownerHold, true);
  }
});

test("an uncommitted import or synthesis intent cannot dispatch its side effect", async () => {
  for (const phase of ["import_begin", "synthesis"]) {
    const f = fixture(), persist = f.context.persist;
    f.context.persist = async () => {
      if (f.context.report.private_voice?.phase === phase) throw new Error("fixture-secret private receipt detail");
      return persist();
    };
    await assert.rejects(runPrivateVoice(f.context, f.ports), /receipt_write_failed_no_replay/);
    assert.equal(f.effects.synthesis, 0);
    if (phase === "import_begin") assert.equal(f.calls.filter(row => row.path === "/api/llm/sovits/imports" && row.body).length, 0);
    assert.equal(f.context.unknown, true); assert.equal(f.context.ownerHold, true);
    assert.deepEqual(f.closed, ["gpt", "sovits", "reference"]);
  }
});
