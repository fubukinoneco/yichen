import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { lstat, readFile, realpath } from "node:fs/promises";
import { dirname, isAbsolute, join, toNamespacedPath } from "node:path";
import { isDeepStrictEqual, promisify } from "node:util";
import { pathKey, systemPowerShell } from "./native-session.mjs";

export const SHARED_SOVITS_MODES = Object.freeze(["cpu_fp32", "gpu_fp32", "gpu_fp16"]);
const LOCK = "runtime/maintenance/dependencies.json";
const SOVITS = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal";
const MANIFEST = "yichen-release-manifest.json";
const HEX = /^[a-f0-9]{64}$/;
const need = (ok, code) => { if (!ok) throw new Error("owner_readback." + code); };
const exactKeys = (value, keys) => value !== null && typeof value === "object" && !Array.isArray(value)
  && isDeepStrictEqual(Object.keys(value).sort(), [...keys].sort());
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const samePath = (left, right) => typeof left === "string" && isAbsolute(left) && pathKey(left) === pathKey(right);
const pid = (value) => Number.isSafeInteger(value) && value > 0;
const ticks = (value) => typeof value === "string" && /^[1-9][0-9]{0,19}$/.test(value);
const runProcess = promisify(execFile);

async function plain(path, directory = false) {
  for (let next = path;; next = dirname(next)) {
    const info = await lstat(next);
    need(!info.isSymbolicLink() && (directory || next !== path ? info.isDirectory() : info.isFile() && info.nlink === 1),
      "shared_sovits_path_invalid");
    if (next === path) need(samePath(await realpath(path), path), "shared_sovits_path_invalid");
    if (dirname(next) === next) return;
  }
}

async function absent(path) {
  try { await lstat(path); return false; }
  catch (error) { if (error.code === "ENOENT") return true; throw error; }
}

async function file(path, limit) {
  await plain(path);
  const before = await lstat(path, { bigint: true });
  need(before.size > 0n && before.size <= BigInt(limit), "shared_sovits_file_size_invalid");
  const bytes = await readFile(path), after = await lstat(path, { bigint: true });
  need(bytes.length === Number(before.size) && ["dev", "ino", "size", "mtimeNs"].every((key) => before[key] === after[key])
    && after.isFile() && after.nlink === 1n, "shared_sovits_file_changed");
  return { path, size: bytes.length, sha256: sha256(bytes), bytes };
}

function json(bytes) {
  return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
}

async function sealedMember(program, manifest, name, limit) {
  const members = manifest.program_files?.filter((entry) => entry.path === name);
  const member = await file(join(program, name), limit);
  need(members?.length === 1 && members[0].size_bytes === member.size && members[0].sha256 === member.sha256,
    "shared_sovits_sealed_member_changed");
  return member;
}

function sharedFamily(lock) {
  const families = lock?.families;
  const family = Array.isArray(families) && families.find((entry) => entry.family === "shared-gpu");
  need(lock?.schema_version === 1 && lock.platform === "windows-x86_64" && families.length === 2
    && new Set(families.map((entry) => entry.family)).size === 2 && families.some((entry) => entry.family === "cpu")
    && family?.admission === "admitted" && isDeepStrictEqual(family.blockers, []) && family.python_abi === "cp310"
    && isDeepStrictEqual(family.consumers, ["sovits"]) && typeof family.supported_program === "string"
    && family.supported_program.length > 0 && Array.isArray(family.wheels) && family.wheels.length <= 256,
  "shared_sovits_lock_not_admitted");
  return family;
}

export function validatePromotedSharedSovitsSnapshot(lock, lockSha, stateRoot, state, ready) {
  const family = sharedFamily(lock), active = state?.active;
  need(exactKeys(state, ["schema_version", "active", "pending"]) && state.schema_version === 1 && state.pending === null
    && exactKeys(active, ["env_id", "family", "lock_sha256", "python_executable", "site_packages", "python_sha256", "supported_program", "packages"])
    && HEX.test(lockSha) && active.family === "shared-gpu" && active.lock_sha256 === lockSha && HEX.test(active.python_sha256)
    && typeof active.env_id === "string" && new RegExp("^g-" + lockSha.slice(0, 12) + "-[a-f0-9]{12}$").test(active.env_id)
    && active.supported_program === family.supported_program && isDeepStrictEqual(active, ready),
  "shared_sovits_active_snapshot_unproved");
  const environment = join(stateRoot, "deps", "env", active.env_id);
  const python = join(environment, "Scripts", "python.exe"), site = join(environment, "Lib", "site-packages");
  need(samePath(active.python_executable, python) && samePath(active.site_packages, site),
    "shared_sovits_active_snapshot_unproved");
  const packages = family.wheels.map(({ distribution, version }) => ({ distribution, version }));
  need(packages.every(({ distribution, version }) => typeof distribution === "string" && /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/.test(distribution)
    && typeof version === "string" && /^[0-9][A-Za-z0-9_.+-]{0,127}$/.test(version))
    && new Set(packages.map(({ distribution }) => distribution.toLowerCase().replaceAll("_", "-"))).size === packages.length
    && isDeepStrictEqual(packages, active.packages), "shared_sovits_lock_packages_changed");
  const versions = Object.fromEntries(packages.map(({ distribution, version }) => [distribution, version]));
  need(/^2\.10\.0\+cu[0-9]+$/.test(versions.torch ?? "") && versions.torchaudio === versions.torch
    && typeof versions.onnxruntime === "string" && versions["onnxruntime-gpu"] === undefined, "shared_sovits_lock_packages_changed");
  const archiveSha = family.python?.archive?.sha256, baseMember = family.python?.executable;
  need(HEX.test(archiveSha ?? "") && typeof baseMember === "string" && baseMember.length <= 256
    && /^(?:[a-zA-Z0-9_-]+\/)*python\.exe$/.test(baseMember), "shared_sovits_base_binding_invalid");
  return { env_id: active.env_id, environment_root: environment, python, python_sha256: active.python_sha256, site_packages: site,
    torch_version: versions.torch, onnxruntime_version: versions.onnxruntime, archive_sha256: archiveSha, base_member: baseMember };
}

export async function readInstalledSharedSovitsBinding(paths, process, seal) {
  const installation = paths.installation, program = dirname(process.executable), build = seal?.build_id;
  need(HEX.test(build ?? "") && HEX.test(seal.manifest_sha256 ?? "") && HEX.test(seal.lock_sha256 ?? ""),
    "shared_sovits_explicit_seals_required");
  await plain(installation, true);
  await plain(paths.data, true);
  need(samePath(paths.data, join(installation, "data")) && await absent(join(paths.data, "system", "maintenance-pending.json"))
    && await absent(join(installation, "active-release.next.json")), "shared_sovits_installed_scope_invalid");
  const activeManifest = await file(join(program, MANIFEST), 32 * 1024 * 1024), release = json(activeManifest.bytes);
  need(activeManifest.sha256 === seal.manifest_sha256 && release.build_id === build && release.activation?.startup_protocol === 2
    && release.package_profile === "internal" && release.release_channel === "internal" && release.temporary_auth_bypass_capable === false
    && Array.isArray(release.program_files) && !release.program_files.some((entry) => entry.path.toLowerCase().startsWith(SOVITS + "/python-runtime/")),
  "shared_sovits_installed_manifest_changed");
  let base = build;
  if (samePath(program, installation)) {
    need(await absent(join(installation, "active-release.json")) && await absent(join(installation, ".r")),
      "shared_sovits_installed_scope_invalid");
  } else {
    need(samePath(program, join(installation, ".r", build.slice(0, 16))), "shared_sovits_installed_scope_invalid");
    const selected = json((await file(join(installation, "active-release.json"), 16 * 1024)).bytes);
    need(exactKeys(selected, ["schema_version", "installation_root", "data_root", "base_build_id", "active_build_id", "previous_build_id", "session_id"])
      && selected.schema_version === 2 && selected.active_build_id === build && HEX.test(selected.base_build_id)
      && samePath(selected.installation_root, installation) && samePath(selected.data_root, paths.data)
      && HEX.test(selected.session_id), "shared_sovits_installed_scope_invalid");
    base = json((await file(join(installation, MANIFEST), 32 * 1024 * 1024)).bytes).build_id;
    need(base === selected.base_build_id, "shared_sovits_installed_scope_invalid");
  }
  await sealedMember(program, release, SOVITS + "/sovits-source.json", 256 * 1024);
  const lock = await sealedMember(program, release, LOCK, 2 * 1024 * 1024);
  need(lock.sha256 === seal.lock_sha256, "shared_sovits_lock_changed");
  const parsedLock = json(lock.bytes);
  sharedFamily(parsedLock);
  // ManagedContext hashes the verbatim canonical installation spelling, not the slot or the Data path.
  const canonical = toNamespacedPath(await realpath(installation)).toLowerCase();
  const stateRoot = join(dirname(installation), "yc-" + sha256(canonical).slice(0, 12));
  const owned = json((await file(join(stateRoot, "owner.json"), 16 * 1024)).bytes);
  need(exactKeys(owned, ["schema_version", "installation_root", "base_build_id"]) && owned.schema_version === 1
    && samePath(owned.installation_root, installation) && owned.base_build_id === base, "shared_sovits_installation_owner_changed");
  const state = await file(join(stateRoot, "deps", "shared-gpu.json"), 256 * 1024), status = json(state.bytes);
  const envId = status?.active?.env_id;
  need(typeof envId === "string" && /^g-[a-f0-9]{12}-[a-f0-9]{12}$/.test(envId), "shared_sovits_active_snapshot_unproved");
  const ready = await file(join(stateRoot, "deps", "env", envId, "ready.json"), 256 * 1024);
  const environment = validatePromotedSharedSovitsSnapshot(parsedLock, lock.sha256, stateRoot, status, json(ready.bytes));
  const { base_member: baseMember, archive_sha256: archiveSha, ...binding } = environment;
  await plain(binding.site_packages, true);
  const index = json((await file(join(stateRoot, "deps", "py", "index", archiveSha + ".json"), 16 * 1024)).bytes);
  need(exactKeys(index, ["root_name", "archive_sha256", "python_sha256"]) && index.archive_sha256 === archiveSha
    && typeof index.root_name === "string" && new RegExp("^p-" + archiveSha.slice(0, 12) + "-[a-f0-9]{12}$").test(index.root_name)
    && HEX.test(index.python_sha256), "shared_sovits_base_binding_invalid");
  const basePython = join(stateRoot, "deps", "py", index.root_name, baseMember);
  need((await file(binding.python, 64 * 1024 * 1024)).sha256 === binding.python_sha256
    && (await file(basePython, 64 * 1024 * 1024)).sha256 === index.python_sha256, "shared_sovits_interpreter_changed");
  return { ...binding, base_python: basePython, base_python_sha256: index.python_sha256,
    lock_path: lock.path, lock_sha256: lock.sha256, managed_state_root: stateRoot, state_sha256: state.sha256,
    ready_sha256: ready.sha256, release_program_root: program, build_id: build, manifest_sha256: activeManifest.sha256 };
}

const READ_WORKER = String.raw`$ErrorActionPreference = 'Stop'
$idText = $env:YICHEN_VERIFY_SHARED_SOVITS_PID
if ($idText -cnotmatch '^[1-9][0-9]*$') { throw 'test.shared_sovits_pid_invalid' }
$worker = Get-Process -Id ([int]$idText) -ErrorAction Stop
$started = $worker.StartTime.ToUniversalTime().Ticks.ToString([Globalization.CultureInfo]::InvariantCulture)
$parent = $worker.Parent
$parentRecord = if ($null -ne $parent) {
    [ordered]@{ pid = [int]$parent.Id; executable = [string]$parent.Path
        creation_ticks_utc = $parent.StartTime.ToUniversalTime().Ticks.ToString([Globalization.CultureInfo]::InvariantCulture) }
} else { $null }
$modules = @($worker.Modules | Where-Object { $_.ModuleName -iin @('torch_cpu.dll', 'torch_cuda.dll', 'onnxruntime_pybind11_state.pyd', 'nvcuda.dll') } |
    ForEach-Object { [ordered]@{ name = [string]$_.ModuleName; path = [string]$_.FileName } })
if ($worker.HasExited) { throw 'test.shared_sovits_worker_exited' }
[ordered]@{ pid = [int]$worker.Id; executable = [string]$worker.Path; creation_ticks_utc = $started
    parent = $parentRecord; modules = $modules } | ConvertTo-Json -Compress -Depth 4
`;

export async function observeInstalledSharedSovitsWorker(workerPid, { runFile = runProcess } = {}) {
  need(pid(workerPid), "shared_sovits_worker_observation_invalid");
  const { stdout } = await runFile(systemPowerShell, ["-NoProfile", "-NonInteractive", "-Command", READ_WORKER],
    { env: { ...process.env, YICHEN_VERIFY_SHARED_SOVITS_PID: String(workerPid) }, windowsHide: true, timeout: 15_000, maxBuffer: 64 * 1024 });
  return JSON.parse(stdout.replace(/^\uFEFF/, ""));
}

export function validateSharedSovitsWorker(observed, workerPid, ownerProcess, binding, mode) {
  need(SHARED_SOVITS_MODES.includes(mode) && pid(workerPid) && observed?.pid === workerPid && ticks(observed.creation_ticks_utc)
    && ticks(ownerProcess?.creation_ticks_utc) && BigInt(observed.creation_ticks_utc) >= BigInt(ownerProcess.creation_ticks_utc),
  "shared_sovits_worker_observation_invalid");
  const parent = observed.parent, redirected = samePath(observed.executable, binding.base_python);
  if (redirected) {
    // On Windows the venv's Scripts/python.exe is a redirector; the real worker PID is the locked base image.
    need(pid(parent?.pid) && parent.pid !== workerPid && samePath(parent.executable, binding.python)
      && ticks(parent.creation_ticks_utc) && BigInt(parent.creation_ticks_utc) <= BigInt(observed.creation_ticks_utc)
      && BigInt(parent.creation_ticks_utc) >= BigInt(ownerProcess.creation_ticks_utc),
    "shared_sovits_worker_interpreter_changed");
  } else need(samePath(observed.executable, binding.python), "shared_sovits_worker_interpreter_changed");
  const modules = observed.modules;
  const member = (name) => {
    const rows = Array.isArray(modules) ? modules.filter((row) => row?.name?.toLowerCase() === name) : [];
    return rows.length === 1 ? rows[0].path : null;
  };
  const torch = member("torch_cpu.dll"), ort = member("onnxruntime_pybind11_state.pyd");
  need(samePath(torch, join(binding.site_packages, "torch", "lib", "torch_cpu.dll"))
    && samePath(ort, join(binding.site_packages, "onnxruntime", "capi", "onnxruntime_pybind11_state.pyd")),
  "shared_sovits_worker_modules_changed");
  const cuda = member("torch_cuda.dll"), driver = member("nvcuda.dll");
  const gpu = mode !== "cpu_fp32";
  if (gpu) need(samePath(cuda, join(binding.site_packages, "torch", "lib", "torch_cuda.dll"))
    && typeof driver === "string" && /^[a-z]:\\.+\\nvcuda\.dll$/i.test(driver), "shared_sovits_worker_cuda_not_observed");
  return { pid: workerPid, executable: observed.executable, creation_ticks_utc: observed.creation_ticks_utc,
    ...(redirected ? { venv_launcher: { pid: parent.pid, executable: parent.executable, creation_ticks_utc: parent.creation_ticks_utc } } : {}),
    loaded_native_modules: { torch_cpu: torch, onnxruntime: ort, ...(gpu ? { torch_cuda: cuda, cuda_driver: driver } : {}) } };
}

export function validateSharedSovitsEffective(health, binding, voice, mode, index) {
  const value = health?.effective;
  need(SHARED_SOVITS_MODES.includes(mode) && (index === 1 || index === 2 && mode === "cpu_fp32")
    && health?.status === "ready" && health.verified_inference === true && health.inference_running === false
    && health.voice === voice && health.mode === mode && value?.ok === true && value.voice === voice
    && value.backend === "minimal_native" && value.effective_mode === mode && value.effective_options?.mode === mode
    && value.effective_options.num_threads === 4 && value.torch_num_threads === 4
    && value.torch_version === binding.torch_version && value.onnxruntime_version === binding.onnxruntime_version
    && value.detected_precision === (mode === "gpu_fp16" ? "float16" : "float32")
    && value.engine_loads === 1 && value.request_index === index && value.engine_reused === (index === 2) && pid(value.worker_pid)
    && Array.isArray(value.sessions) && value.sessions.length > 0
    && value.sessions.every((row) => row?.graph === "g2pW.onnx" && row.cuda_requested === false && row.fallback_disabled === true
      && isDeepStrictEqual(row.providers, ["CPUExecutionProvider"])
      && Number.isSafeInteger(row.request_runs) && row.request_runs >= 0),
  "shared_sovits_effective_receipt_invalid");
  return { mode, precision: value.detected_precision, torch_version: value.torch_version, onnxruntime_version: value.onnxruntime_version,
    worker_pid: value.worker_pid, engine_loads: 1, request_index: index, engine_reused: value.engine_reused,
    auxiliary_text_frontend_provider: "CPUExecutionProvider" };
}
