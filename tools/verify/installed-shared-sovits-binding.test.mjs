import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, sep, toNamespacedPath } from "node:path";
import test from "node:test";
import { readInstalledSharedSovitsBinding, validatePromotedSharedSovitsSnapshot, validateSharedSovitsEffective,
  validateSharedSovitsWorker } from "./installed-shared-sovits-binding.mjs";
import { runInstalledSharedSovitsSpeech } from "./internal-release-owner-readback.mjs";

const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const build = "a".repeat(64), archive = "e".repeat(64), voice = "voice-approved-test";
const channelId = "gpt_sovits_minimal", model = "gpt_sovits_minimal_v2proplus";
const modeList = ["cpu_fp32", "gpu_fp32", "gpu_fp16"];
const lockMember = "runtime/maintenance/dependencies.json";
const marker = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/sovits-source.json";

async function fixture(t, { managed = false, blocked = false } = {}) {
  const parent = await realpath(tmpdir()), workspace = await mkdtemp(join(parent, "shared-sovits-"));
  t.after(async () => {
    assert.ok((await realpath(workspace)).startsWith(parent + sep));
    await rm(workspace, { recursive: true, force: true });
  });
  const fixtureRoot = join(workspace, ".validation", "fresh"), installation = join(fixtureRoot, "installed-baseline");
  const root = join(workspace, ".validation", "speech"), data = join(installation, "data");
  await mkdir(data, { recursive: true });
  await mkdir(root);
  const program = managed ? join(installation, ".r", build.slice(0, 16)) : installation;
  const baseBuild = managed ? "c".repeat(64) : build;
  const save = async (path, value) => {
    const bytes = Buffer.from(typeof value === "string" ? value : JSON.stringify(value));
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, bytes);
    return { sha256: hash(bytes), size_bytes: bytes.length };
  };
  const packages = [{ distribution: "torch", version: "2.10.0+cu128" }, { distribution: "torchaudio", version: "2.10.0+cu128" },
    { distribution: "onnxruntime", version: "1.22.0" }];
  const supported = ">=0.1.2, <0.2.0";
  const lock = { schema_version: 1, platform: "windows-x86_64", families: [
    { family: "cpu", admission: "blocked" },
    { family: "shared-gpu", admission: blocked ? "blocked" : "admitted", blockers: blocked ? ["test_blocked"] : [],
      python_abi: "cp310", consumers: ["sovits"], supported_program: supported,
      python: { archive: { sha256: archive }, executable: "python/python.exe" }, wheels: packages },
  ] };
  const markerEntry = await save(join(program, marker), { test_fixture_only: true });
  const lockEntry = await save(join(program, lockMember), lock);
  const manifest = { build_id: build, activation: { startup_protocol: 2 }, package_profile: "internal",
    release_channel: "internal", temporary_auth_bypass_capable: false,
    program_files: [{ path: marker, ...markerEntry }, { path: lockMember, ...lockEntry }] };
  const manifestEntry = await save(join(program, "yichen-release-manifest.json"), manifest);
  if (managed) {
    await save(join(installation, "yichen-release-manifest.json"), { build_id: baseBuild });
    await save(join(installation, "active-release.json"), { schema_version: 2, installation_root: installation, data_root: data,
      base_build_id: baseBuild, active_build_id: build, previous_build_id: baseBuild, session_id: "b".repeat(64) });
  }
  const canonical = toNamespacedPath(await realpath(installation)).toLowerCase();
  const stateRoot = join(dirname(installation), "yc-" + hash(canonical).slice(0, 12));
  const envId = "g-" + lockEntry.sha256.slice(0, 12) + "-" + "f".repeat(12);
  const envRoot = join(stateRoot, "deps", "env", envId);
  const site = join(envRoot, "Lib", "site-packages"), venv = join(envRoot, "Scripts", "python.exe");
  const baseName = "p-" + archive.slice(0, 12) + "-" + "1".repeat(12);
  const basePython = join(stateRoot, "deps", "py", baseName, "python", "python.exe");
  await mkdir(site, { recursive: true });
  const py = await save(venv, "synthetic redirector binary");
  const base = await save(basePython, "synthetic base binary");
  const active = { env_id: envId, family: "shared-gpu", lock_sha256: lockEntry.sha256,
    python_executable: toNamespacedPath(venv), site_packages: toNamespacedPath(site), python_sha256: py.sha256,
    packages, supported_program: supported };
  const state = { schema_version: 1, active, pending: null };
  const statePath = join(stateRoot, "deps", "shared-gpu.json");
  await save(statePath, state);
  await save(join(envRoot, "ready.json"), active);
  await save(join(stateRoot, "owner.json"), { schema_version: 1, installation_root: toNamespacedPath(installation), base_build_id: baseBuild });
  await save(join(stateRoot, "deps", "py", "index", archive + ".json"), { root_name: baseName, archive_sha256: archive, python_sha256: base.sha256 });
  const source = { build_id: build, manifest_sha256: manifestEntry.sha256, lock_sha256: lockEntry.sha256,
    person_id: "b".repeat(64), device_id: "a".repeat(32), workspace_id: "f".repeat(32),
    process: { pid: 31, executable: join(program, "yichen.exe"), creation_ticks_utc: "10" }, voice_id: voice };
  return { paths: { workspace, fixtureRoot, root, installation, data }, stateRoot, statePath, state, active, lock, source, site, venv, basePython, program, save };
}

function health(worker, mode, index) {
  return { status: "ready", verified_inference: true, inference_running: false, voice, mode,
    effective: { ok: true, voice, effective_mode: mode, effective_options: { mode, num_threads: 4 }, torch_num_threads: 4,
      torch_version: "2.10.0+cu128", onnxruntime_version: "1.22.0", backend: "minimal_native",
      detected_precision: mode === "gpu_fp16" ? "float16" : "float32", engine_loads: 1, request_index: index, engine_reused: index === 2,
      worker_pid: worker, sessions: [{ graph: "g2pW.onnx", providers: ["CPUExecutionProvider"], cuda_requested: false,
        fallback_disabled: true, request_runs: 1 }] } };
}

function worker(fixture, id, mode) {
  return { pid: id, executable: fixture.basePython, creation_ticks_utc: String(id + 1),
    parent: { pid: id - 1, executable: fixture.venv, creation_ticks_utc: String(id) },
    modules: [{ name: "torch_cpu.dll", path: join(fixture.site, "torch", "lib", "torch_cpu.dll") },
      { name: "onnxruntime_pybind11_state.pyd", path: join(fixture.site, "onnxruntime", "capi", "onnxruntime_pybind11_state.pyd") },
      ...(mode === "cpu_fp32" ? [] : [{ name: "torch_cuda.dll", path: join(fixture.site, "torch", "lib", "torch_cuda.dll") },
        { name: "nvcuda.dll", path: "C:\\Windows\\System32\\nvcuda.dll" }])] };
}

test("the installed binding requires the exact short selection and promoted lock, ready and both interpreters", async (t) => {
  const f = await fixture(t, { managed: true });
  const read = () => readInstalledSharedSovitsBinding(f.paths, f.source.process, f.source);
  const binding = await read();
  assert.equal(binding.torch_version, "2.10.0+cu128");
  assert.equal(binding.python, f.venv);
  assert.equal(binding.base_python, f.basePython);
  assert.equal(binding.release_program_root, f.program);
  const missingReady = { ...f.active, python_sha256: build };
  for (const [changed, ready] of [
    [{ ...f.state, pending: f.active }, f.active],
    [{ ...f.state, active: null }, f.active],
    [f.state, missingReady],
    [{ ...f.state, active: { ...f.active, python_executable: f.basePython } }, { ...f.active, python_executable: f.basePython }],
  ]) assert.throws(() => validatePromotedSharedSovitsSnapshot(f.lock, f.source.lock_sha256, f.stateRoot, changed, ready), /snapshot_unproved/);
  await f.save(f.venv, "different binary");
  await assert.rejects(read(), /interpreter_changed/);
});

test("blocked sealed locks cannot stand in for an installed environment even with fixture files", async (t) => {
  const f = await fixture(t, { blocked: true });
  await assert.rejects(readInstalledSharedSovitsBinding(f.paths, f.source.process, f.source), /lock_not_admitted/);
});

test("effective modes distinguish CPU auxiliary ONNX from CUDA torch and require actual worker ancestry and modules", async (t) => {
  const f = await fixture(t), binding = await readInstalledSharedSovitsBinding(f.paths, f.source.process, f.source);
  for (const mode of modeList) {
    const view = health(70, mode, 1);
    assert.equal(validateSharedSovitsEffective(view, binding, voice, mode, 1).worker_pid, 70);
    const observation = worker(f, 70, mode);
    assert.equal(validateSharedSovitsWorker(observation, 70, f.source.process, binding, mode).venv_launcher.executable, f.venv);
    assert.throws(() => validateSharedSovitsWorker({ ...observation, parent: { ...observation.parent, executable: f.basePython } },
      70, f.source.process, binding, mode), /interpreter_changed/);
    assert.throws(() => validateSharedSovitsWorker({ ...observation, modules: observation.modules.slice(1) },
      70, f.source.process, binding, mode), /modules_changed/);
  }
  for (const mutate of [
    (value) => { value.effective.torch_version = "2.10.0+cpu"; },
    (value) => { value.effective.detected_precision = "float32"; },
    (value) => { value.effective.effective_mode = "cpu_fp32"; },
    (value) => { value.effective.sessions[0].providers = ["CUDAExecutionProvider", "CPUExecutionProvider"]; },
    (value) => { value.effective.engine_reused = true; },
  ]) {
    const value = health(70, "gpu_fp16", 1); mutate(value);
    assert.throws(() => validateSharedSovitsEffective(value, binding, voice, "gpu_fp16", 1), /effective_receipt_invalid/);
  }
  const gpu = worker(f, 70, "gpu_fp16");
  assert.throws(() => validateSharedSovitsWorker({ ...gpu, modules: gpu.modules.filter((entry) => entry.name !== "nvcuda.dll") },
    70, f.source.process, binding, "gpu_fp16"), /cuda_not_observed/);
});

function wave() {
  const bytes = Buffer.alloc(46);
  bytes.write("RIFF", 0); bytes.writeUInt32LE(38, 4); bytes.write("WAVEfmt ", 8);
  bytes.writeUInt32LE(16, 16); bytes.writeUInt16LE(1, 20); bytes.writeUInt16LE(1, 22);
  bytes.writeUInt32LE(32000, 24); bytes.writeUInt32LE(64000, 28); bytes.writeUInt16LE(2, 32); bytes.writeUInt16LE(16, 34);
  bytes.write("data", 36); bytes.writeUInt32LE(2, 40); bytes.writeInt16LE(1024, 44);
  return bytes;
}

async function fixtureFrontend(t, f, { failGpu = false } = {}) {
  const token = "e".repeat(64), audio = wave(), dispatched = [];
  let channel = { channel_id: channelId, provider_id: channelId, adapter: channelId, channel_role: "tts", enabled: true,
    auth_kind: "none", api_key_present: false, credential_ref_present: false,
    models: [{ model_id: model, operations: ["text_to_speech"] }], options: { voice, mode: "cpu_fp32", num_threads: 4 } };
  const roles = { tts: { enabled: true, channel_id: channelId, model_id: model }, primary_chat: null };
  let effective = null, index = 0, lastId = 0;
  const server = createServer(async (request, response) => {
    const send = (body, status = 200) => {
      response.writeHead(status, { "Content-Type": "application/json" }); response.end(JSON.stringify(body));
    };
    try {
      assert.equal(request.headers["x-yichen-embed-token"], token);
      const url = request.url;
      if (url.startsWith("/api/test/attachments/") && request.method === "GET") {
        response.writeHead(200, { "Content-Type": "audio/wav", "Content-Length": audio.length }); return response.end(audio);
      }
      if (request.method === "GET") {
        if (url === "/api/settings") return send({ roles });
        assert.equal(url, "/api/llm/channels");
        return send({ channels: [{ ...channel, local_voice_catalog: [{ voice_id: voice }] }],
          runtime: { channels: { [channelId]: effective } } });
      }
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      const body = JSON.parse(Buffer.concat(chunks).toString());
      if (url === "/api/llm/sovits/dependencies/check") {
        assert.deepEqual(body, {});
        dispatched.push("check"); return send({ schema_version: 1, available: true, modes: modeList, missing: [], code: null });
      }
      if (url === "/api/llm/channels") {
        const { original_channel_id, api_key, ...rest } = body;
        assert.equal(original_channel_id, channelId); assert.equal(api_key, "");
        assert.deepEqual(rest, { ...channel, options: { ...channel.options, mode: body.options.mode } });
        channel = rest; effective = null; index = 0;
        dispatched.push("set:" + channel.options.mode); return send({});
      }
      assert.equal(url, "/api/test/speech/synthesize");
      assert.equal(typeof body.text, "string");
      const mode = channel.options.mode;
      dispatched.push("synth:" + mode);
      if (failGpu && mode === "gpu_fp32") {
        if (failGpu === "transport") return request.socket.destroy();
        return send({ error: "SOVITS-INFERENCE" }, 409);
      }
      const id = "att_" + (++lastId).toString(16).padStart(32, "0");
      effective = health(70 + modeList.indexOf(mode) * 5, mode, ++index);
      return send({ attachment_id: id, media_type: "audio", mime_type: "audio/wav", size_bytes: audio.length,
        file_name: "clip.wav", content_url: "/api/test/attachments/" + id }, 201);
    } catch {
      return send({ error: "test.fixture_unexpected_call" }, 500);
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => { await new Promise((resolve) => server.close(resolve)); });
  const context = { paths: f.paths, report: {}, peer: { exitRequested: false },
    identity: { person_id: f.source.person_id, device_id: f.source.device_id },
    native: { findOwnedProcess: async () => f.source.process },
    call: async (_name, command) => {
      if (command === "identity.auth_status") return { phase: "authenticated", session_kind: "formal_device",
        person_id: f.source.person_id, device_id: f.source.device_id, personal_workspace_id: f.source.workspace_id };
      if (command === "desktop.version_maintenance") return { installation_root: f.paths.installation, data_root: f.paths.data,
        program_root: f.program, release: { build_id: f.source.build_id } };
      assert.equal(command, "beichen.frontend_embed_info");
      return { url: "http://127.0.0.1:" + server.address().port + "/#access_token=" + token };
    } };
  return { context, dispatched, options: { observeWorker: async (id) => worker(f, id, channel.options.mode) }, token };
}

test("authenticated loopback hook sequences CPU reuse and both GPU modes, without replay or non-speech calls", { skip: process.platform !== "win32" }, async (t) => {
  const f = await fixture(t);
  const { context, dispatched, options, token } = await fixtureFrontend(t, f);
  const result = await runInstalledSharedSovitsSpeech(context, f.source, options);
  assert.equal(result.status, "passed");
  assert.deepEqual(result.attempts.map((a) => [a.mode, a.effective.request_index, a.worker.pid, a.pcm.nonzero_samples]),
    [["cpu_fp32", 1, 70, 1], ["cpu_fp32", 2, 70, 1], ["gpu_fp32", 1, 75, 1], ["gpu_fp16", 1, 80, 1]]);
  assert.deepEqual(dispatched, ["check", "synth:cpu_fp32", "synth:cpu_fp32", "set:gpu_fp32", "synth:gpu_fp32", "set:gpu_fp16", "synth:gpu_fp16"]);
  assert.ok(!(await readFile(result.receipt_artifact, "utf8")).includes(token));
  await assert.rejects(runInstalledSharedSovitsSpeech(context, f.source, options), /scope_required/);
  const restartedObserver = { ...context, report: {}, installedSharedSovitsPhase: undefined };
  await assert.rejects(runInstalledSharedSovitsSpeech(restartedObserver, f.source, options), /already_attempted_no_replay/);
});

test("a failed GPU dispatch retains the two observed CPU results and does not retry or try FP16", { skip: process.platform !== "win32" }, async (t) => {
  const f = await fixture(t), { context, dispatched, options } = await fixtureFrontend(t, f, { failGpu: true });
  await assert.rejects(runInstalledSharedSovitsSpeech(context, f.source, options), /failed_no_replay/);
  const receipt = context.report.installed_shared_sovits_speech;
  assert.equal(receipt.status, "failed_no_replay");
  assert.equal(receipt.http_failure.code, "SOVITS-INFERENCE");
  assert.deepEqual(receipt.attempts.map((a) => a.status), ["passed", "passed", "dispatch_attempted"]);
  assert.deepEqual(dispatched, ["check", "synth:cpu_fp32", "synth:cpu_fp32", "set:gpu_fp32", "synth:gpu_fp32"]);
});

test("a blocked lock or unknown original GPU HTTP outcome admits no later request", { skip: process.platform !== "win32" }, async (t) => {
  const blocked = await fixture(t, { blocked: true }), attempt = await fixtureFrontend(t, blocked);
  await assert.rejects(runInstalledSharedSovitsSpeech(attempt.context, blocked.source, attempt.options), /failed_no_replay/);
  assert.equal(attempt.context.report.installed_shared_sovits_speech.error_code, "owner_readback.shared_sovits_lock_not_admitted");
  assert.deepEqual(attempt.dispatched, []);
  const f = await fixture(t), { context, dispatched, options } = await fixtureFrontend(t, f, { failGpu: "transport" });
  await assert.rejects(runInstalledSharedSovitsSpeech(context, f.source, options), /failed_no_replay/);
  assert.equal(context.report.installed_shared_sovits_speech.http_failure.outcome, "unknown");
  assert.deepEqual(dispatched, ["check", "synth:cpu_fp32", "synth:cpu_fp32", "set:gpu_fp32", "synth:gpu_fp32"]);
});
