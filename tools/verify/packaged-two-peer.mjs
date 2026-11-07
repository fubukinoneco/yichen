import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createWriteStream } from "node:fs";
import { link, mkdir, readFile, readdir, symlink, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { dirname, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { promisify } from "node:util";
import { distribution, resourceInterval } from "./pixel-performance-metrics.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const sharp = require(process.env.YICHEN_SHARP_PACKAGE ?? "sharp");
const executable = resolve(process.argv[2] ?? "");
const sourceOnly = process.env.YICHEN_TEST_SOURCE_ONLY === "1";
assert.ok(executable.endsWith(sourceOnly ? "yichen-desktop.exe" : "yichen.exe"), "Pass the explicitly selected source or packaged executable");
const relayOnly = process.env.YICHEN_TEST_SCENARIO === "guest-relay-only";
const pixelOnly = process.env.YICHEN_TEST_SCENARIO === "pixel-performance-only";
const performanceOnly = process.env.YICHEN_TEST_SCENARIO === "guest-performance" || relayOnly || pixelOnly;
const root = resolve("runtime_state", `packaged-two-peer-${Date.now()}-${randomBytes(4).toString("hex")}`);
await mkdir(root, { recursive: true });
const report = { executable, root, scope: "two packaged processes, loopback TLS; not public Internet", checks: [] };
if (sourceOnly) report.scope = "two optimized source processes with explicit dependency runtimes, loopback TLS; no package generated; not public Internet";
const animationAudit = ["animation-audit", "animation-seat-only", "animation-frames-only"].includes(process.env.YICHEN_TEST_SCENARIO);
const positionOnly = process.env.YICHEN_TEST_SCENARIO === "position-only" || animationAudit || performanceOnly;
const peers = [];
const allocatedPorts = new Set();
const runFile = promisify(execFile);
const delay = (ms) => new Promise((done) => setTimeout(done, ms));

async function availablePort() {
  const server = createServer();
  await new Promise((done, reject) => server.once("error", reject).listen(0, "127.0.0.1", done));
  const port = server.address().port;
  await new Promise((done) => server.close(done));
  if (allocatedPorts.has(port)) return availablePort();
  allocatedPorts.add(port);
  return port;
}

async function check(name, action) {
  const start = performance.now();
  try {
    const value = await action();
    report.checks.push({ name, status: "passed", duration_ms: Math.round(performance.now() - start) });
    console.log(`${name}: passed`);
    return value;
  } catch (error) {
    report.checks.push({ name, status: "failed", duration_ms: Math.round(performance.now() - start), error: String(error.message).slice(0, 300),
      ...(error.actual instanceof Error ? { actual_error: error.actual.message.slice(0, 300) } : {}) });
    throw error;
  }
}

async function attempt(name, action) {
  try { return await check(name, action); }
  catch (error) { console.error(`${name}: ${String(error.message).slice(0, 180)}`); return null; }
}

async function processMetrics(peer) {
  const { stdout } = await runFile("pwsh", ["-NoProfile", "-Command",
    `$rootPid=${peer.child.pid}
$begin=[System.Diagnostics.Stopwatch]::GetTimestamp()
$rows=Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId
$ids=[System.Collections.Generic.HashSet[int]]::new()
$null=$ids.Add($rootPid)
do { $added=$false; foreach($row in $rows) { if($ids.Contains([int]$row.ParentProcessId) -and $ids.Add([int]$row.ProcessId)) { $added=$true } } } while($added)
$items=@(Get-Process -Id @($ids) -ErrorAction SilentlyContinue | Select-Object Id,ProcessName,CPU,WorkingSet64,PrivateMemorySize64,@{n='StartTimeTicks';e={$_.StartTime.ToUniversalTime().Ticks.ToString()}})
$main=$items | Where-Object Id -eq $rootPid
$end=[System.Diagnostics.Stopwatch]::GetTimestamp()
$missing=@($ids | Where-Object { $_ -notin $items.Id })
@{main=$main; tree=$items;observed_at_ms=([double]$begin+($end-$begin)/2)*1000/[System.Diagnostics.Stopwatch]::Frequency;snapshot_duration_ms=($end-$begin)*1000/[System.Diagnostics.Stopwatch]::Frequency;logical_cpu_count=[Environment]::ProcessorCount;missing_process_ids=$missing} | ConvertTo-Json -Depth 4 -Compress`],
  { windowsHide: true, timeout: 10_000 });
  const parsed = JSON.parse(stdout);
  assert.ok(parsed.main && Array.isArray(parsed.tree) && Number.isFinite(parsed.observed_at_ms));
  return { ...parsed, ...parsed.main };
}

async function visibleSharedRoomIdleSample() {
  const baseline = await Promise.all(peers.map(processMetrics));
  await delay(30_000);
  for (let index = 0; index < peers.length; index++) {
    const end = await processMetrics(peers[index]);
    const beforeById = new Map(baseline[index].tree.map((item) => [item.Id, item.CPU]));
    const common = end.tree.filter((item) => beforeById.has(item.Id));
    const elapsedMs = end.observed_at_ms - baseline[index].observed_at_ms;
    const cpuSeconds = common.reduce((sum, item) => sum + Math.max(0, item.CPU - beforeById.get(item.Id)), 0);
    report.checks.push({ name: `${peers[index].label}-connected-room-idle-resource-sample`, status: "measured",
      scope: "A's original room and B visiting A visible; no model request in flight. Owned processes present in both samples; excludes newly started or exited processes",
      elapsed_ms: elapsedMs, cpu_seconds: cpuSeconds, one_core_utilization_percent: cpuSeconds * 100_000 / elapsedMs,
      process_count: common.length,
      processes: common.map((item) => ({ id: item.Id, name: item.ProcessName,
        cpu_seconds: Math.max(0, item.CPU - beforeById.get(item.Id)),
        working_set_bytes: item.WorkingSet64, private_memory_bytes: item.PrivateMemorySize64 })) });
  }
}

async function frontendApi(peer, path, payload) {
  assert.ok(peer.frontend);
  const response = await fetch(new URL(path, peer.frontend.origin), {
    method: payload === undefined ? "GET" : "POST",
    headers: { "X-Yichen-Embed-Token": peer.frontend.token, "Content-Type": "application/json" },
    ...(payload === undefined ? {} : { body: JSON.stringify(payload) }),
    signal: AbortSignal.timeout(120_000),
  });
  const data = await response.json();
  if (!response.ok) throw new Error(`Native settings request failed (${response.status})`);
  return data;
}

async function configureVolcengine(peer) {
  const source = JSON.parse(await readFile(process.env.YICHEN_TEST_VOLC_CHANNEL_CONFIG, "utf8"));
  const channel = source.channels.find((item) => item.channel_id === "volcengine" && item.enabled && item.api_key);
  assert.ok(channel, "Authorized Volcengine channel is not configured");
  const model = channel.models.find((item) => item.operations.includes("chat"));
  assert.ok(model);
  const info = await invoke(peer, "beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false });
  const address = new URL(info.url);
  peer.frontend = { origin: address.origin, token: new URLSearchParams(address.hash.slice(1)).get("access_token") };
  assert.ok(peer.frontend.token);
  await frontendApi(peer, "/api/llm/channels", { ...channel, max_concurrent: 1 });
  await frontendApi(peer, "/api/settings", { channel_id: channel.channel_id, model_id: model.model_id });
  report.checks.push({ name: `${peer.label}-volcengine-configured`, status: "passed", channel_id: channel.channel_id, model_id: model.model_id });
}

async function nativeModelReply(peer, text, timeoutMs = 240_000, afterAccepted = null) {
  const requestId = `conversation-isolated-model-${randomBytes(8).toString("hex")}`;
  const sessionId = "desktop-conversation";
  const listener = await peer.page.evaluate(async (requestId) => {
    window.__isolatedModelTerminals ??= new Map();
    const handler = window.__TAURI_INTERNALS__.transformCallback((event) => {
      const update = event.payload?.payload;
      if (update?.request_id === requestId && ["completed", "failed", "cancelled", "interaction"].includes(update.kind)) {
        window.__isolatedModelTerminals.set(requestId, { kind: update.kind, code: update.code });
      }
    });
    const eventId = await window.__TAURI_INTERNALS__.invoke("plugin:event|listen", {
      event: "beichen:conversation-update", target: { kind: "Any" }, handler,
    });
    return { eventId, handler };
  }, requestId);
  try {
  await invoke(peer, "workspace_activate", "workspace.activate", { workspace_id: peer.identity.personal_workspace_id });
  await invoke(peer, "beichen_conversation_send", "beichen.conversation_send", {
    request_id: requestId, session_id: sessionId, text, attachments: [], context_text: "", context_attachments: [],
    speech_input: false, speech_output: false, speech_voice_id: null,
    activity_context: { projection: { schema_version: 1,
      surface: { kind: "desktop", surface_id: "desktop.main", title: "Isolated acceptance" },
      workspace: { workspace_id: peer.identity.personal_workspace_id, display_name: "Isolated personal workspace" },
      component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] },
  });
  if (afterAccepted) await afterAccepted(requestId);
  const deadline = performance.now() + timeoutMs;
  await delay(1000);
  while (performance.now() < deadline) {
    const terminal = await peer.page.evaluate((id) => window.__isolatedModelTerminals.get(id), requestId);
    if (terminal && terminal.kind !== "completed") throw new Error(`Model request ${terminal.kind}: ${terminal.code ?? "interaction requires review"}`);
    if (terminal?.kind === "completed") {
      const history = await invoke(peer, "beichen_conversation_history_messages", "beichen.conversation_history_messages", {
        workspace_id: peer.identity.personal_workspace_id, session_id: sessionId, cursor: null,
      });
      const reply = history.messages.find((item) => item.request_id === requestId && item.role === "assistant");
      if (reply) {
        assert.ok(reply.text.trim());
        return { requestId, sessionId, reply };
      }
    }
    await delay(2000);
  }
  throw new Error("Real model reply deadline exceeded; request not retried");
  } finally {
    await peer.page.evaluate(async ({ eventId, handler, requestId }) => {
      window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener("beichen:conversation-update", eventId);
      await window.__TAURI_INTERNALS__.invoke("plugin:event|unlisten", { event: "beichen:conversation-update", eventId });
      window.__TAURI_INTERNALS__.unregisterCallback(handler);
      window.__isolatedModelTerminals.delete(requestId);
    }, { ...listener, requestId });
  }
}

async function invoke(peer, commandName, command, payload, timeoutMs = 180_000) {
  const request = { protocol_version: { major: 0, minor: 1 },
    trace: { trace_id: randomBytes(16).toString("hex"), span_id: randomBytes(8).toString("hex") },
    command_id: `peer-check-${randomBytes(8).toString("hex")}`, command, payload };
  let timer;
  let response;
  try {
    response = await Promise.race([
      peer.page.evaluate(async ({ commandName, request }) =>
        window.__TAURI_INTERNALS__.invoke(commandName, { request }), { commandName, request }),
      new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`${command}: test deadline exceeded; outcome unknown, not retried`)), timeoutMs); }),
    ]);
  } catch (error) {
    const phase = [peer.label, command, payload?.operation ?? payload?.action,
      Number.isInteger(payload?.arguments?.byte_offset) ? `offset=${payload.arguments.byte_offset}` : null]
      .filter(Boolean).join(" / ");
    throw new Error(`${phase}: ${String(error.message).slice(0, 220)}`, { cause: error });
  } finally { clearTimeout(timer); }
  assert.equal(response.command_id, request.command_id);
  if (response.outcome.status !== "succeeded") {
    throw new Error(`${peer.label} / ${command} / ${payload?.operation ?? payload?.action ?? "result"}: ${response.outcome.error.code}`);
  }
  return response.outcome.data;
}

async function startPeer(label, address) {
  const resumed = process.env.YICHEN_TEST_SCENARIO === "formal-readback" && process.env.YICHEN_TEST_RESUME_ROOT;
  if (resumed) {
    assert.match(resolve(resumed).replaceAll("\\", "/"), /^I:\/yichen\/runtime_state\/packaged-two-peer-\d+-[a-f0-9]{8}$/i,
      "Resume only a retained isolated two-peer test root, never an official user data root");
  }
  const directory = resolve(resumed || root, label);
  await mkdir(directory, { recursive: true });
  const installation = resolve(root, `${label}-installation`);
  async function stage(source, target) {
    await mkdir(target, { recursive: true });
    for (const entry of await readdir(source, { withFileTypes: true })) {
      const from = resolve(source, entry.name);
      const to = resolve(target, entry.name);
      if (entry.isDirectory()) await stage(from, to);
      else if (entry.isFile()) await link(from, to);
      else throw new Error("Candidate installation must not contain symbolic links");
    }
  }
  // The product deliberately permits only one process per installation path.
  // Hard links preserve packaged bytes without bypassing that production guard.
  const peerExecutable = resolve(installation, "yichen.exe");
  if (sourceOnly) {
    for (const name of ["YICHEN_BEICHEN_RUNTIME_ROOT", "YICHEN_POSTGRES_RUNTIME_ROOT", "YICHEN_LLM_WORKBENCH_RUNTIME_ROOT"]) {
      assert.ok(process.env[name], `Source test requires an explicit ${name}`);
    }
    await mkdir(installation, { recursive: true });
    await link(executable, peerExecutable);
    const dependencyInstallation = resolve(process.env.YICHEN_TEST_DEPENDENCY_INSTALLATION_ROOT ?? "");
    assert.ok(process.env.YICHEN_TEST_DEPENDENCY_INSTALLATION_ROOT, "Source diagnostic needs a read-only dependency installation");
    const runtime = resolve(installation, "runtime");
    await mkdir(runtime, { recursive: true });
    for (const name of ["ocr-runtime", "model-assets"]) {
      await symlink(resolve(dependencyInstallation, "runtime", name), resolve(runtime, name), "junction");
    }
    for (const name of ["ocr-runtime-manifest.json"]) {
      await link(resolve(dependencyInstallation, "runtime", name), resolve(runtime, name));
    }
    await symlink(resolve(dependencyInstallation, "tool_packages"), resolve(installation, "tool_packages"), "junction");
  } else await stage(dirname(executable), installation);
  const port = await availablePort();
  const child = spawn(peerExecutable, [], { cwd: installation, windowsHide: true,
    env: { ...process.env, YICHEN_DATA_ROOT: directory,
      WEBVIEW2_USER_DATA_FOLDER: resolve(directory, "webview2-profile"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1` },
    stdio: ["ignore", "pipe", "pipe"] });
  child.stdout.pipe(createWriteStream(resolve(directory, "stdout.log"), { flags: "a" }));
  child.stderr.pipe(createWriteStream(resolve(directory, "stderr.log"), { flags: "a" }));
  const peer = { label, address, child, directory, installation };
  peers.push(peer);
  const deadline = performance.now() + 90_000;
  let endpoint;
  while (performance.now() < deadline) {
    if (child.exitCode !== null) throw new Error(`${label}: exited before CDP ready (${child.exitCode})`);
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/version`, { signal: AbortSignal.timeout(1000) });
      endpoint = (await response.json()).webSocketDebuggerUrl;
      if (endpoint) break;
    } catch { /* Startup is bounded; no business mutations are retried. */ }
    await delay(500);
  }
  assert.ok(endpoint, `${label}: WebView2 local test endpoint unavailable`);
  peer.browser = await chromium.connectOverCDP(endpoint, { timeout: 90_000 });
  peer.page = peer.browser.contexts().flatMap((context) => context.pages())[0];
  assert.ok(peer.page);
  peer.page.setDefaultTimeout(90_000);
  await peer.page.waitForFunction(() => typeof window.__TAURI_INTERNALS__?.invoke === "function");
  peer.pageErrors = [];
  peer.page.on("pageerror", (error) => peer.pageErrors.push(error.message));
  return peer;
}

async function captureTestGovernanceCredential(peer) {
  assert.equal(peer.directory, resolve(root, peer.label), "Never retire credentials from a retained resume source");
  assert.ok(peer.page && peer.child.exitCode === null, "Native test peer unavailable before public governance capture");
  const identity = peer.identity ?? await invoke(peer, "identity_auth_status", "identity.auth_status", {}, 5000);
  assert.equal(identity.phase, "authenticated");
  assert.match(identity.person_id, /^[a-f0-9]{64}$/);
  assert.match(identity.device_id, /^[a-f0-9]{32}$/);
  const nativePrincipal = createHash("sha256").update("yichen.native-device-principal.v1\0")
    .update(identity.person_id).update("\0").update(identity.device_id).digest("hex");
  let timer;
  let page;
  try {
    page = await Promise.race([
      peer.page.evaluate(async () => window.__TAURI_INTERNALS__.invoke("governance_settings_page", {
        request: { dataset: "external_core_admins", limit: 100, offset: 0 },
      })),
      new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("Public governance metadata capture timed out")), 5000); }),
    ]);
  } finally { clearTimeout(timer); }
  assert.equal(page?.offset, 0);
  assert.equal(page.limit, 100);
  assert.equal(page.total, 1, "A fresh isolated peer must have exactly its own bootstrap governance record");
  assert.ok(Array.isArray(page.records) && page.records.length === 1);
  const record = page.records[0];
  assert.equal(record.identity_person_id, nativePrincipal);
  assert.equal(record.status, "active");
  assert.equal(record.credential_state, "ready");
  assert.match(record.person_id, /^PID_[0-9A-HJKMNP-TV-Z]{26}$/);
  assert.match(record.credential_record_id, /^gcred[a-f0-9]{32}$/);
  assert.ok(Number.isSafeInteger(record.credential_revision) && record.credential_revision > 0);
  const entry = { peer: peer.label, owner_person_id: identity.person_id, device_id: identity.device_id,
    native_principal_id: nativePrincipal, voter_person_id: record.person_id,
    credential_record_id: record.credential_record_id, credential_revision: record.credential_revision };
  const manifest = report.test_credential_manifest ??= { schema_version: 1,
    source: "governance_settings_page.external_core_admins", source_root: root, entries: [] };
  const previous = manifest.entries.find((item) => item.peer === peer.label);
  if (previous) assert.deepEqual(entry, previous, "The isolated fixture does not rotate governance credentials");
  else manifest.entries.push(entry);
  // Persist only public identifiers while this authenticated test process still owns their source.
  await writeFile(resolve(root, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
}

async function configure(peer) {
  const existing = await invoke(peer, "identity_auth_status", "identity.auth_status", {});
  if (existing.phase === "authenticated") peer.identity = existing;
  else {
    const credential = `Isolated-${randomBytes(16).toString("hex")}`;
    await invoke(peer, "identity_create", "identity.create", {
      account_name: `test-peer-${peer.label}`, display_name: `Isolated Peer ${peer.label}`,
      device_name: `Test Device ${peer.label}`, passphrase: credential,
    });
    const confirmed = await invoke(peer, "identity_confirm_backup", "identity.confirm_backup", {});
    peer.identity = confirmed.status;
  }
  assert.equal(peer.identity.phase, "authenticated");
  const mode = await invoke(peer, "runtime_mode_status", "runtime.mode_status", {});
  await invoke(peer, "runtime_mode_change", "runtime.mode_change", { mode: "hybrid", expected_revision: mode.revision });
  const network = await invoke(peer, "interconnect_network_settings_status", "interconnect.network_settings.status", {});
  peer.personalPort = await availablePort();
  peer.serverPort = await availablePort();
  await invoke(peer, "interconnect_network_settings_update", "interconnect.network_settings.update", {
    expected_revision: network.revision, personal_device_port: peer.personalPort, circle_server_port: peer.serverPort,
  });
  await peer.page.reload();
  await peer.page.waitForFunction(() => typeof window.__TAURI_INTERNALS__?.invoke === "function");
  const deadline = performance.now() + 120_000;
  let lastError;
  while (performance.now() < deadline) {
    try {
      await captureTestGovernanceCredential(peer);
      return;
    } catch (error) { lastError = error; }
    await delay(1000);
  }
  throw new Error(`${peer.label}: authenticated governance readiness did not complete: ${String(lastError?.message).slice(0, 120)}`);
}

async function capability(peer, workspace, content, action, arguments_, effect = "read_only") {
  const key = effect === "mutation" ? randomBytes(16).toString("hex") : null;
  return invoke(peer, "workspace_remote_capability_invoke", "workspace.remote_capability.invoke", {
    workspace_id: workspace, content_id: content, action, effect,
    arguments: key ? { ...arguments_, mutation_id: key } : arguments_,
    ...(key ? { idempotency_key: key } : {}),
  });
}

async function localCapability(peer, workspace, content, action, arguments_, effect = "read_only") {
  const key = effect === "mutation" ? randomBytes(16).toString("hex") : null;
  return invoke(peer, "server_local_capability_invoke", "server.local_capability.invoke", {
    workspace_id: workspace, content_id: content, action, effect,
    arguments: key ? { ...arguments_, mutation_id: key } : arguments_,
    ...(key ? { idempotency_key: key } : {}),
  });
}

async function appearanceResource(peer, workspace, operation, arguments_, local = false) {
  return (await invoke(peer, local ? "server_local_resource_invoke" : "workspace_remote_resource_invoke",
    local ? "server.local_resource.invoke" : "workspace.remote_resource.invoke", {
      workspace_id: workspace, content_id: "server.pixel_room", operation, effect: "read_only", arguments: arguments_,
    })).data;
}

async function selectSyntheticPixelAiAvatar(peer, pngName, name) {
  await invoke(peer, "workspace_activate", "workspace.activate", { workspace_id: peer.identity.personal_workspace_id });
  const before = await invoke(peer, "pixel_ai_avatar_read", "personal.pixel_room.ai_avatar.read", { person_id: peer.identity.person_id });
  const installedBytes = await readFile(resolve("assets/ai-avatar/pixel-room/xiaochen/frames", pngName));
  // Same accepted pixels, distinct lossless PNG encoding exercises a cold transfer, not installed-asset reuse.
  const bytes = await sharp(installedBytes).png({ compressionLevel: 0 }).toBuffer();
  assert.notEqual(createHash("sha256").update(bytes).digest("hex"), createHash("sha256").update(installedBytes).digest("hex"));
  const mutation = async (action, args) => {
    const key = randomBytes(16).toString("hex");
    return (await invoke(peer, "personal_pixel_room_invoke", "personal.pixel_room.invoke", {
      workspace_id: peer.identity.personal_workspace_id, content_id: "system.pixel_room", action, effect: "mutation",
      idempotency_key: key, arguments: { ...args, mutation_id: key },
    })).data;
  };
  const begin = await mutation("pixel_room.image_upload_begin", { mime_type: "image/png", display_name: pngName,
    total_byte_length: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") });
  for (let offset = 0, index = 0; offset < bytes.length; offset += 16384, index++) {
    await mutation("pixel_room.image_upload_part", { upload_id: begin.upload_id, part_index: index,
      bytes_base64: bytes.subarray(offset, offset + 16384).toString("base64url") });
  }
  const finished = await mutation("pixel_room.image_upload_finish", { upload_id: begin.upload_id });
  const image = { kind: "asset", assetRef: finished.asset.assetRef, width: 128, height: 128 };
  const character = { id: "character-synthetic-peer-ai", ownerId: peer.identity.person_id, name, image };
  const selected = await invoke(peer, "pixel_ai_avatar_select", "personal.pixel_room.ai_avatar.select", {
    person_id: peer.identity.person_id, expected_content_version: before.content_version,
    character_definition: character, mutation_id: randomBytes(16).toString("hex"),
  });
  assert.equal(selected.source_owner_id, peer.identity.person_id);
  assert.equal(selected.workspace_id, peer.identity.personal_workspace_id);
  assert.equal(selected.default_selected, false);
  assert.notEqual(selected.content_version, before.content_version);
  const persisted = await invoke(peer, "pixel_ai_avatar_read", "personal.pixel_room.ai_avatar.read", { person_id: peer.identity.person_id });
  assert.deepEqual(persisted, selected);
  await assert.rejects(() => invoke(peer, "pixel_ai_avatar_select", "personal.pixel_room.ai_avatar.select", {
    person_id: "f".repeat(64), expected_content_version: selected.content_version, character_definition: character,
    mutation_id: randomBytes(16).toString("hex"),
  }), /source_owner_mismatch/);
  return { selected, bytes };
}

async function pixelAiAppearanceRoundtrip(host, client) {
  const test = client.serverTest;
  assert.equal(test?.host, host);
  const defaultHost = await invoke(host, "pixel_ai_avatar_read", "personal.pixel_room.ai_avatar.read", { person_id: host.identity.person_id });
  const defaultClient = await invoke(client, "pixel_ai_avatar_read", "personal.pixel_room.ai_avatar.read", { person_id: client.identity.person_id });
  assert.ok(defaultHost.default_selected && defaultClient.default_selected);
  assert.equal(defaultHost.content_version, defaultClient.content_version, "Installed standard version is identity-independent, not the user avatar");
  const original = await publishedRoomDocument(client, client.identity.personal_workspace_id, true);
  let previousVersion;
  const readAsset = async (peer, args, asset, local, requireCached = false) => {
    const chunks = [];
    let offset = 0;
    let networkBytes = 0;
    for (let part = 0; part < 128; part++) {
      const result = await appearanceResource(peer, test.workspace, "pixel_room.appearance.asset.read",
        { ...args, asset_id: asset.asset_id, byte_offset: offset, max_bytes: 16384 }, local);
      assert.equal(result.asset_id, asset.asset_id);
      assert.equal(result.sha256, asset.sha256);
      assert.equal(result.byte_length, asset.byte_length);
      assert.equal(result.range.byte_offset, offset);
      const chunk = Buffer.from(result.range.bytes_base64, "base64url");
      assert.ok(chunk.length > 0 && chunk.length <= 16384);
      assert.equal(result.range.next_byte_offset, offset + chunk.length);
      if (requireCached) {
        assert.equal(result.cache_hit, true);
        assert.equal(result.network_asset_bytes, 0, "A normal repeated read must not retransmit PNG fragments");
      }
      chunks.push(chunk);
      networkBytes += result.network_asset_bytes ?? 0;
      offset = result.range.next_byte_offset;
      assert.equal(result.range.eof, offset === asset.byte_length);
      if (result.range.eof) return { bytes: Buffer.concat(chunks), networkBytes };
    }
    throw new Error("Appearance image exceeded its bounded fragment count");
  };
  try {
  for (const [png, name] of [["idle-left-0.png", "Synthetic B appearance 1"], ["idle-right-0.png", "Synthetic B appearance 2"]]) {
    const { selected, bytes } = await selectSyntheticPixelAiAvatar(client, png, name);
    assert.notEqual(selected.content_version, previousVersion);
    await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: test.workspace });
    let probe;
    const deadline = performance.now() + 95_000;
    do {
      probe = await appearanceResource(host, test.workspace, "pixel_room.appearance.describe", { member_id: test.member.member_id }, true);
      if (probe.content_version === selected.content_version) break;
      await delay(2500);
    } while (performance.now() < deadline);
    assert.equal(probe.content_version, selected.content_version, "Persistent authenticated sync must publish the visitor's own selected appearance");
    assert.equal(probe.person_id, client.identity.person_id);
    assert.equal(probe.unique_uploaded_asset_bytes, bytes.length, "The isolated unfamiliar PNG must traverse the authenticated upload path");
    const args = { member_id: test.member.member_id, content_version: selected.content_version, byte_offset: 0, max_bytes: 16384 };
    const manifestRange = await appearanceResource(host, test.workspace, "pixel_room.appearance.manifest.read", args, true);
    assert.ok(manifestRange.eof, "The single-image fixture has one bounded descriptor");
    const manifest = JSON.parse(manifestRange.fragment);
    assert.deepEqual(manifest.character, selected.character_definition);
    assert.equal(manifest.assets.length, 1);
    const asset = manifest.assets[0];
    const first = await readAsset(host, args, asset, true);
    const delivered = first.bytes;
    assert.deepEqual(delivered, bytes);
    assert.equal(createHash("sha256").update(delivered).digest("hex"), asset.sha256);
    const unchanged = await appearanceResource(host, test.workspace, "pixel_room.appearance.manifest.read", { ...args, known_version: selected.content_version }, true);
    assert.equal(unchanged.cached, true);
    assert.equal(unchanged.fragment, "");
    const receiverManifest = await appearanceResource(client, test.workspace, "pixel_room.appearance.manifest.read", args);
    assert.ok(receiverManifest.eof);
    assert.deepEqual(JSON.parse(receiverManifest.fragment), manifest);
    const receiverFirst = await readAsset(client, args, asset, false);
    assert.deepEqual(receiverFirst.bytes, bytes);
    const cached = await readAsset(client, args, asset, false, true);
    assert.deepEqual(cached.bytes, bytes);
    const presence = await localCapability(host, test.workspace, "server.pixel_room", "pixel_room.world_presence_list", {});
    const actor = presence.data.snapshot.actors.find((item) => item.actor_id === `beichen:${test.member.member_id}`);
    assert.equal(actor.appearance_version, selected.content_version);
    await host.page.waitForFunction(({ actorId, version }) => {
      const actor = document.querySelector(`[data-actor="${actorId}"]`);
      const image = actor?.querySelector(".pixel-scene-person-art img");
      return actor?.dataset.appearanceVersion === version && image?.complete && image.naturalWidth === 128;
    }, { actorId: actor.actor_id, version: selected.content_version }, { timeout: 25_000 });
    report.checks.push({ name: `${client.label}-appearance-${name}`, status: "measured", content_version: selected.content_version,
      descriptor_bytes: Buffer.byteLength(manifestRange.fragment), image_bytes: delivered.length,
      unique_uploaded_asset_bytes: probe.unique_uploaded_asset_bytes,
      first_receiver_network_asset_bytes: receiverFirst.networkBytes,
      repeated_receiver_network_asset_bytes: cached.networkBytes,
      scope: "Application payload and native persistent-cache reads, not TLS total bandwidth" });
    previousVersion = selected.content_version;
  }
  } finally {
    await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: client.identity.personal_workspace_id });
    const current = await invoke(client, "pixel_ai_avatar_read", "personal.pixel_room.ai_avatar.read", { person_id: client.identity.person_id });
    const restored = await invoke(client, "pixel_ai_avatar_select", "personal.pixel_room.ai_avatar.select", {
      person_id: client.identity.person_id, expected_content_version: current.content_version,
      character_definition: defaultClient.character_definition, mutation_id: randomBytes(16).toString("hex"),
    });
    assert.equal(restored.content_version, defaultClient.content_version);
    assert.ok(restored.character_definition.characterAnimations.sit && restored.character_definition.characterAnimations.lie);
    await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: test.workspace });
    const deadline = performance.now() + 95_000;
    let probe;
    do {
      probe = await appearanceResource(host, test.workspace, "pixel_room.appearance.describe", { member_id: test.member.member_id }, true);
      if (probe.content_version === restored.content_version) break;
      await delay(2500);
    } while (performance.now() < deadline);
    assert.equal(probe.content_version, restored.content_version);
    for (const peer of [host, client]) await peer.page.waitForFunction(({ actorId, version }) => {
      const actor = [...document.querySelectorAll('.pixel-scene-person[data-actor]')].find((item) => item.dataset.actor === actorId);
      return actor?.dataset.appearanceVersion === version;
    }, { actorId: `beichen:${test.member.member_id}`, version: restored.content_version }, { timeout: 30_000 });
    report.checks.push({ name: "appearance-fixture-restores-complete-original-action-pack", status: "passed", content_version: restored.content_version });
  }
  const unchangedRoom = await publishedRoomDocument(client, client.identity.personal_workspace_id, true);
  assert.deepEqual(unchangedRoom.world, original.world, "AI selection cannot overwrite the visitor's private room or user avatar");
  await host.page.screenshot({ path: resolve(host.directory, "guest-selected-ai-appearance.png") });
}

async function publishedRoomDocument(peer, workspace, native = false) {
  await invoke(peer, "workspace_activate", "workspace.activate", { workspace_id: workspace });
  const fragments = [];
  let offset = 0;
  let revision = null;
  let sourceRevision = null;
  let source = null;
  let totalBytes = null;
  for (let part = 0; part < 128; part++) {
    const args = { channel: "published", byte_offset: offset, max_bytes: 32768,
      expected_revision: revision, expected_source_revision: sourceRevision };
    const result = native
      ? await invoke(peer, "personal_pixel_room_invoke", "personal.pixel_room.invoke", {
        workspace_id: workspace, content_id: "system.pixel_room", action: "pixel_room.world_read",
        effect: "read_only", arguments: args,
      })
      : await capability(peer, workspace, "server.pixel_room", "pixel_room.world_read", args);
    const range = result.data.range;
    assert.equal(range.source_channel, "published");
    if (revision !== null) {
      assert.equal(range.revision, revision);
      assert.equal(range.source_revision, sourceRevision);
      assert.equal(range.total_byte_length, totalBytes);
      if (!native) assert.deepEqual(range.published_source, source);
    }
    revision = range.revision;
    sourceRevision = range.source_revision;
    totalBytes = range.total_byte_length;
    source = native ? null : range.published_source;
    assert.ok(totalBytes > 0 && totalBytes <= 2 * 1024 * 1024);
    fragments.push(range.fragment);
    if (range.next_byte_offset === null) {
      const encoded = fragments.join("");
      assert.equal(Buffer.byteLength(encoded), totalBytes);
      return { world: JSON.parse(encoded), source, revision, total_bytes: totalBytes, fragments: fragments.length };
    }
    assert.ok(range.next_byte_offset > offset);
    offset = range.next_byte_offset;
  }
  throw new Error("Published room exceeded its bounded fragment count");
}

async function sameOwnerRoomSource(host, client) {
  assert.equal(client.serverTest?.host, host);
  const original = await publishedRoomDocument(host, host.identity.personal_workspace_id, true);
  const projected = await publishedRoomDocument(client, client.serverTest.workspace);
  assert.equal(projected.source.owner_person_id, host.identity.person_id);
  assert.equal(projected.source.personal_workspace_id, host.identity.personal_workspace_id);
  assert.notEqual(projected.source.personal_workspace_id, client.identity.personal_workspace_id);
  assert.deepEqual(projected.world, original.world, "Visitor must read the original owner's exact published document");
  assert.equal(projected.revision, original.revision);
  const clientOriginal = await publishedRoomDocument(client, client.identity.personal_workspace_id, true);
  assert.equal(clientOriginal.world.ownerId, client.identity.person_id);
  assert.notEqual(clientOriginal.world.ownerId, projected.world.ownerId);
  report.checks.push({ name: `${host.label}-original-${client.label}-projection-source`, status: "measured",
    owner_person_id: projected.source.owner_person_id, personal_workspace_id: projected.source.personal_workspace_id,
    revision: projected.revision, total_bytes: projected.total_bytes, fragment_count: projected.fragments });
}

async function serverGroupDialogue(host, client) {
  const test = client.serverTest;
  assert.equal(test?.host, host);
  await invoke(host, "workspace_activate", "workspace.activate", { workspace_id: host.identity.personal_workspace_id });
  await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: test.workspace });
  const content = "server.conversation";
  const ownDirectory = await localCapability(host, test.workspace, content, "conversation.directory", {
    after_member_id: null, limit: 100,
  });
  const owner = ownDirectory.data.directory.members.find((member) => member.is_self);
  assert.ok(owner);
  assert.notEqual(owner.member_id, test.member.member_id);
  const create = async (label) => (await capability(client, test.workspace, content, "conversation.group_create", {
    display_name: label, member_ids: [owner.member_id],
  }, "mutation")).data.result;
  const group = await create(`Isolated group ${client.label}`);
  assert.equal(group.creator_member_id, test.member.member_id);
  assert.equal(group.member_count, 2);
  const members = (await capability(client, test.workspace, content, "conversation.thread_members", {
    thread_id: group.thread_id, after_member_id: null, limit: 100,
  })).data.member_page;
  assert.equal(members.kind, "group");
  assert.deepEqual(members.members.map((member) => member.member_id).sort(), [owner.member_id, test.member.member_id].sort());
  const body = `Current group body from ${client.label}`;
  const sent = (await capability(client, test.workspace, content, "conversation.message_send", {
    target: { kind: "group", thread_id: group.thread_id }, reply_to_message_id: null, body_text: body,
  }, "mutation")).data.result;
  assert.equal(sent.message.author_member_id, test.member.member_id);
  const history = (await localCapability(host, test.workspace, content, "conversation.messages_list", {
    thread_id: group.thread_id, before_thread_sequence: null, limit: 50,
  })).data.message_page;
  assert.ok(history.messages.some((message) => message.message_id === sent.message.message_id && message.body_text === body));
  await assert.rejects(() => localCapability(host, test.workspace, content, "conversation.group_dissolve", {
    thread_id: group.thread_id,
  }, "mutation"), /remote\.capability_forbidden/);
  await assert.rejects(() => capability(client, test.workspace, content, "conversation.group_manage_list", {
    after_thread_id: null, limit: 50,
  }), /remote\.capability_(operation_unsupported|forbidden)/);
  const dissolved = (await capability(client, test.workspace, content, "conversation.group_dissolve", {
    thread_id: group.thread_id,
  }, "mutation")).data.result;
  assert.equal(dissolved.thread_id, group.thread_id);
  const managed = await create(`Host-managed isolated group ${client.label}`);
  const management = (await localCapability(host, test.workspace, content, "conversation.group_manage_list", {
    after_thread_id: null, limit: 50,
  })).data.group_page;
  assert.ok(management.groups.some((entry) => entry.thread_id === managed.thread_id));
  await localCapability(host, test.workspace, content, "conversation.group_manage_dissolve", {
    thread_id: managed.thread_id,
  }, "mutation");
  const publicMessage = (await capability(client, test.workspace, content, "conversation.message_send", {
    target: { kind: "public_room" }, reply_to_message_id: null, body_text: "Public room remains available",
  }, "mutation")).data.result;
  await assert.rejects(() => localCapability(host, test.workspace, content, "conversation.group_manage_dissolve", {
    thread_id: publicMessage.thread.thread_id,
  }, "mutation"), /remote\.capability_(forbidden|target_not_found)/);
  return { workspace: test.workspace, creator_member_id: group.creator_member_id, owner_member_id: owner.member_id,
    participants: members.members.map(({ member_id, display_name }) => ({ member_id, display_name })),
    group_thread_id: group.thread_id, managed_group_thread_id: managed.thread_id };
}

async function closeProjectionViews(client) {
  const closed = [];
  for (const target of ["system.pixel_room", "system.conversation"]) {
    const frame = client.page.locator(`[data-window-id="fixed-module:${target}"]`);
    if (await frame.count()) {
      const unlock = frame.getByRole("button", { name: "解锁视窗", exact: true });
      if (await unlock.count()) await unlock.click();
      await frame.getByRole("button", { name: "关闭窗口", exact: true }).click();
      await frame.waitFor({ state: "detached" });
      closed.push(target);
    }
  }
  return closed;
}

async function closedViewKeepalive(host, client) {
  const test = client.serverTest;
  assert.equal(test?.host, host);
  const before = await invoke(host, "server_control_snapshot", "server.control.snapshot", {});
  const memberBefore = before.members.find((member) => member.member_id === test.member.member_id);
  assert.ok(memberBefore);
  const actorId = `member:${test.member.member_id}`;
  const initialRoom = await localCapability(host, test.workspace, "server.pixel_room", "pixel_room.world_presence_list", {});
  const initialActor = initialRoom.data.snapshot.actors.find((actor) => actor.actor_id === actorId);
  assert.ok(initialActor, "The connected guest must be projected before its views close");
  await closeProjectionViews(client);
  const closedAt = Date.now();
  await delay(70_000);
  const after = await invoke(host, "server_control_snapshot", "server.control.snapshot", {});
  const memberAfter = after.members.find((member) => member.member_id === test.member.member_id);
  assert.ok(memberAfter, "Closing projection views must not remove membership");
  assert.ok(memberAfter.last_interaction_at_unix_ms > closedAt + 20_000,
    "The authenticated background connection must renew well after view cleanup, not just from a late closing request");
  assert.ok(memberAfter.last_interaction_at_unix_ms > (memberBefore.last_interaction_at_unix_ms ?? 0));
  const currentRoom = await localCapability(host, test.workspace, "server.pixel_room", "pixel_room.world_presence_list", {});
  const currentActor = currentRoom.data.snapshot.actors.find((actor) => actor.actor_id === actorId);
  assert.ok(currentActor, "Closing views must not remove a still-connected guest from the owner's room");
  assert.equal(currentActor.map_id, initialActor.map_id);
  assert.notEqual(currentActor.status_text, "睡觉中");
  return { workspace: test.workspace, member_id: test.member.member_id, closed_at_ms: closedAt,
    before_ms: memberBefore.last_interaction_at_unix_ms, after_ms: memberAfter.last_interaction_at_unix_ms,
    retained_actor_id: currentActor.actor_id, retained_map: currentActor.map_id,
    evidence: "Normal owner monitoring readback after closing pixel/chat projection views; no client IPC requests during the wait" };
}

async function personalLink(host, client) {
  await invoke(host, "workspace_activate", "workspace.activate", { workspace_id: host.identity.personal_workspace_id });
  await invoke(host, "workspace_interconnect_set_personal_hosting", "workspace.interconnect.personal_hosting_set", { enabled: true });
  const snapshot = await invoke(host, "workspace_interconnect_snapshot", "workspace.interconnect.snapshot", {});
  assert.ok(snapshot.personal_hosting.invitation_code);
  const joined = await invoke(client, "workspace_interconnect_join", "workspace.interconnect.join", {
    target: "personal_device", invitation_code: snapshot.personal_hosting.invitation_code,
  });
  assert.ok(joined.workspaces.entries.some((entry) => entry.kind === "trusted_device" && entry.workspace_id === host.identity.personal_workspace_id));
  await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: host.identity.personal_workspace_id });
  const source = await capability(client, host.identity.personal_workspace_id, "system.pixel_room", "pixel_room.source", {});
  assert.equal(source.data.source_owner_id, host.identity.person_id);
  assert.equal(source.data.workspace_id, host.identity.personal_workspace_id);
}

async function nativePixelRoom(peer, workspaceId = peer.identity.personal_workspace_id, scope = "personal") {
  await invoke(peer, "workspace_activate", "workspace.activate", { workspace_id: workspaceId });
  const windowId = "fixed-module:system.pixel_room";
  if (scope === "server") {
    await peer.page.reload();
    await peer.page.getByRole("navigation", { name: "当前工作区工具栏" })
      .getByRole("button", { name: "模组", exact: true }).click();
    await peer.page.locator(".module-sidebar-list").getByRole("button", { name: /^像素房间/ }).click();
  } else {
  const snapshot = await invoke(peer, "desktop_layout_load", "desktop.layout_load", { desktop_id: "desktop.personal" });
  const desktop = snapshot.desktops.find((item) => item.desktop_id === snapshot.active_desktop_id);
  assert.ok(desktop);
  const zOrder = Math.max(0, ...desktop.windows.map((item) => item.z_order)) + 1;
  desktop.windows = desktop.windows.filter((item) => item.window_id !== windowId);
  desktop.windows.push({ window_id: windowId, kind: "fixed_module", target_id: "system.pixel_room",
    component_id: null, view_id: null, style_profile_ref: null, browser_url: null, browser_label: null,
    rect: { x: 40, y: 40, width: 1000, height: 650 }, z_order: zOrder, maximized: false,
    presentation: "desktop", hidden: false, locked: false });
  desktop.active_window_id = windowId;
  await invoke(peer, "desktop_layout_save", "desktop.layout_save", {
    precondition: { target_type: "desktop.layout", target_id: snapshot.desktop_id, expected_revision: snapshot.revision }, snapshot,
  });
  await peer.page.reload();
  }
  const window = peer.page.locator(`[data-window-id="${windowId}"]`);
  await window.waitFor({ state: "visible" });
  const enable = window.getByRole("button", { name: "开启像素房间", exact: true });
  if (await enable.count()) await enable.click();
  const room = window.locator(".world-room");
  await room.waitFor({ state: "visible" });
  await room.locator(".pixel-scene-world-map").waitFor({ state: "visible" });
  await room.locator("canvas.pixel-scene-floor").waitFor({ state: "visible" });
  await peer.page.waitForFunction(() => {
    const room = document.querySelector('[data-window-id="fixed-module:system.pixel_room"] .world-room');
    const images = [...(room?.querySelectorAll(".pixel-scene-sprite-avatar img") ?? [])];
    return images.length > 0 && images.every((image) => image.complete && image.naturalWidth > 0);
  });
  const rendered = await room.evaluate((element) => {
    const canvas = element.querySelector("canvas.pixel-scene-floor");
    const pixels = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    const colors = new Set();
    let visible = false;
    for (let index = 0; index < pixels.length; index += 4) {
      if (pixels[index + 3]) visible = true;
      colors.add(`${pixels[index]},${pixels[index + 1]},${pixels[index + 2]},${pixels[index + 3]}`);
      if (visible && colors.size > 4) break;
    }
    return { width: canvas.width, height: canvas.height, visible, color_count: colors.size,
      fallback_images: element.querySelectorAll(".pixel-scene-sprite-avatar[data-fallback]").length };
  });
  assert.ok(rendered.width > 0 && rendered.height > 0 && rendered.visible && rendered.color_count > 4);
  await room.screenshot({ path: resolve(peer.directory, `${scope}-pixel-room.png`) });
  if (scope === "personal") peer.nativeRoom = room;
  report.checks.push({ name: `${peer.label}-${scope}-pixel-room-canvas`, status: "measured", ...rendered });
}

async function trustedSharedProjection(host, client) {
  const workspace = client.serverTest.workspace;
  await personalLink(host, client);
  const source = (await capability(client, host.identity.personal_workspace_id,
    "system.personal_projection", "personal_projection.source", {})).data;
  assert.equal(source.source_owner_id, host.identity.person_id);
  assert.equal(source.server_workspace_id, workspace);
  assert.equal(source.personal_workspace_id, host.identity.personal_workspace_id);
  assert.ok(source.page.fixed_modules.every((module)=>
    ["server.conversation","server.pixel_room"].includes(module.module_id)));
  assert.deepEqual(source.page.components, []);
  const project = async (content, action, args, effect="read_only") => {
    const key = effect === "mutation" ? randomBytes(16).toString("hex") : null;
    const result = await invoke(client,"workspace_remote_capability_invoke","workspace.remote_capability.invoke",{
      workspace_id:host.identity.personal_workspace_id,content_id:"system.personal_projection",
      action:"personal_projection.capability",effect,
      ...(key?{idempotency_key:key}:{}),
      arguments:{expected_server_workspace_id:workspace,content_id:content,action,
        arguments:key?{...args,mutation_id:key}:args},
    });
    return result.data.result.data;
  };
  const directory = (await project("server.conversation","conversation.directory",{
    after_member_id:null,limit:100,
  })).directory;
  const owner = directory.members.find((member)=>member.is_self);
  assert.ok(owner);
  assert.notEqual(owner.member_id,client.serverTest.member.member_id);
  const group = (await localCapability(host,workspace,"server.conversation","conversation.group_create",{
    display_name:"Trusted source projection group",member_ids:[client.serverTest.member.member_id],
  },"mutation")).data.result;
  const members = (await project("server.conversation","conversation.thread_members",{
    thread_id:group.thread_id,after_member_id:null,limit:100,
  })).member_page;
  assert.deepEqual(members.members.map((member)=>member.member_id).sort(),
    [owner.member_id,client.serverTest.member.member_id].sort());
  const body = `Trusted source group sentence ${randomBytes(4).toString("hex")}`;
  const sent = (await project("server.conversation","conversation.message_send",{
    target:{kind:"group",thread_id:group.thread_id},reply_to_message_id:null,body_text:body,
  },"mutation")).result;
  assert.equal(sent.message.author_member_id,owner.member_id);
  assert.equal(sent.message.author_role_kind,"core_administrator");
  const received = (await localCapability(host,workspace,"server.conversation","conversation.messages_list",{
    thread_id:group.thread_id,before_thread_sequence:null,limit:50,
  })).data.message_page;
  assert.ok(received.messages.some((message)=>message.message_id===sent.message.message_id&&message.body_text===body));
  const threads = (await project("server.conversation","conversation.threads_list",{
    snapshot_workspace_event_sequence:null,before_workspace_event_sequence:null,before_thread_id:null,limit:50,
  })).thread_page;
  assert.ok(threads.threads.some((thread)=>thread.thread_id===group.thread_id));
  await project("server.conversation","conversation.read_update",{
    thread_id:group.thread_id,last_read_thread_sequence:sent.message.thread_sequence,
  },"mutation");
  await assert.rejects(()=>project("server.conversation","conversation.group_manage_list",{
    after_thread_id:null,limit:50,
  }),/personal\.projection_operation_forbidden/);
  await assert.rejects(()=>project("server.conversation","conversation.message_send",{
    target:{kind:"group",thread_id:group.thread_id},reply_to_message_id:null,
    body_text:"Rejected forged author",author_member_id:client.serverTest.member.member_id,
  },"mutation"),/remote\.capability_arguments_invalid/);
  const localRoom = (await localCapability(host,workspace,"server.pixel_room","pixel_room.world_read",{
    channel:"published",byte_offset:0,max_bytes:32768,expected_revision:null,expected_source_revision:null,
  })).data.range;
  const projectedRoom = (await project("server.pixel_room","pixel_room.world_read",{
    channel:"published",byte_offset:0,max_bytes:32768,expected_revision:null,expected_source_revision:null,
  })).range;
  assert.deepEqual(projectedRoom,localRoom);
  const presence = (await project("server.pixel_room","pixel_room.world_presence_list",{})).snapshot;
  assert.ok(presence.actors.some((actor)=>actor.actor_id===`member:${client.serverTest.member.member_id}`));
  const before = (await localCapability(host,workspace,"server.conversation","conversation.directory",{
    after_member_id:null,limit:100,
  })).data.directory.members.map(({member_id})=>member_id).sort();
  await closeProjectionViews(client);
  await project("server.pixel_room","pixel_room.world_presence_list",{});
  const after = (await localCapability(host,workspace,"server.conversation","conversation.directory",{
    after_member_id:null,limit:100,
  })).data.directory.members.map(({member_id})=>member_id).sort();
  assert.deepEqual(after,before,"Trusted projection must not create or alter server members");
  await invoke(client,"workspace_activate","workspace.activate",{workspace_id:workspace});
  await nativePixelRoom(client,workspace,"server");
  return {source_owner_id:source.source_owner_id,personal_workspace_id:source.personal_workspace_id,
    server_workspace_id:workspace,owner_actor_id:owner.member_id,thread_id:group.thread_id,
    message_id:sent.message.message_id,pixel_dynamic_actor_count:presence.actors.length};
}

async function sameOwnerRoomActors(host, client) {
  const required = ["owner", "beichen", `member:${client.serverTest.member.member_id}`];
  for (const peer of [host, client]) {
    await peer.page.waitForFunction((ids) => {
      const actors = new Set([...document.querySelectorAll(
        '[data-window-id="fixed-module:system.pixel_room"] .pixel-scene-person[data-actor]',
      )].map((element) => element.dataset.actor));
      return ids.every((id) => actors.has(id));
    }, required, { timeout: 40_000 });
  }
  // Allow one visible-view dynamic refresh, without changing either person's position.
  await delay(6_000);
  const read = (peer) => peer.page.locator('[data-window-id="fixed-module:system.pixel_room"]')
    .evaluate((element) => [...element.querySelectorAll('.pixel-scene-person[data-actor]')]
      .map((actor) => ({ id: actor.dataset.actor, map: actor.dataset.map, cell: actor.dataset.cell }))
      .sort((left, right) => left.id.localeCompare(right.id)));
  let original;
  let projected;
  const observations = [];
  const convergenceDeadline = performance.now() + 30_000;
  do {
    original = await read(host);
    projected = await read(client);
    assert.equal(new Set(original.map((actor) => actor.id)).size, original.length);
    assert.equal(new Set(projected.map((actor) => actor.id)).size, projected.length);
    observations.push({ observed_at_ms: Math.round(performance.now()), original, projected });
    if (JSON.stringify(projected) === JSON.stringify(original)) break;
    await delay(2000);
  } while (performance.now() < convergenceDeadline);
  await writeFile(resolve(root, "owner-room-actors-observed.json"), `${JSON.stringify({
    scope: "Bounded visible-view convergence, not atomic snapshots while a person moves",
    observations,
  }, null, 2)}\n`);
  assert.deepEqual(projected, original, "Same owner's room must have the same actor IDs, maps and positions");
  assert.ok(original.every((actor) => actor.id !== "beichen:server"));
  const dynamic = await capability(client, client.serverTest.workspace, "server.pixel_room", "pixel_room.world_presence_list", {});
  report.checks.push({ name: `${host.label}-shared-dynamic-description-size`, status: "measured",
    scope: "UTF-8 application snapshot body, not TLS overhead, assets or total network bandwidth",
    byte_length: Buffer.byteLength(JSON.stringify(dynamic.data.snapshot)),
    actor_count: dynamic.data.snapshot.actors.length });
  for (const peer of [host, client]) {
    await peer.page.locator('[data-window-id="fixed-module:system.pixel_room"] .world-room')
      .screenshot({ path: resolve(peer.directory, `${host.label}-owner-shared-actors.png`) });
  }
  report.checks.push({ name: `${host.label}-native-${client.label}-visiting-same-actors`, status: "measured", actors: original });
  const byCell = new Map();
  for (const actor of original) {
    const key = `${actor.map}:${actor.cell}`;
    const occupants = byCell.get(key) ?? [];
    occupants.push(actor.id);
    byCell.set(key, occupants);
  }
  const overlaps = [...byCell].filter(([, actors]) => actors.length > 1)
    .map(([cell, actors]) => ({ cell, actors }));
  if (overlaps.length) report.checks.push({ name: "initial-entry-or-companion-overlap", status: "accepted_fallback",
    scope: "User-approved special entry/reconnect overlap; no arbitrary displacement or actor suppression", overlaps });
  return true;
}

async function pixelPositionDomain() {
  const uiRequire = createRequire(resolve("apps/yichen-desktop-ui/package.json"));
  const esbuild = uiRequire("esbuild");
  const bundle = await esbuild.build({ stdin: {
    contents: `export { worldToScene, gridToPoint, pointToGrid } from './scene-world.ts';
export { findPath } from './world-model.ts';
export { planOwnBeichenPosition } from './beichen-position-command.ts';
export { walkable, definitionFor } from './scene/model.ts';
export { planFurnitureUse } from './scene/runtime.ts';
export { resolveAvatarCharacter, avatarAnimationClip } from './scene/characters.ts';
export { beichenPositionArguments } from '../../platform/pixel-beichen-position.ts';`,
    resolveDir: resolve("apps/yichen-desktop-ui/src/modules/pixel-room"), loader: "ts",
  }, bundle: true, write: false, format: "esm", platform: "node", logLevel: "silent" });
  return import(`data:text/javascript;base64,${Buffer.from(bundle.outputFiles[0].text).toString("base64")}`);
}

async function guestModelRelay(host, guest) {
  await configureVolcengine(guest);
  const settings = await frontendApi(guest, "/api/framework/settings");
  assert.equal(settings.join_connected_servers, false);
  await frontendApi(guest, "/api/framework/settings", {
    expected_revision: settings.revision, group_require_trigger: settings.group_require_trigger,
    group_regex_triggers: settings.group_regex_triggers, join_connected_servers: true,
  });
  const workspace = guest.serverTest.workspace;
  const hostFramework = (await localCapability(host, workspace, "server.conversation",
    "conversation.framework_profile", { known_revision: null })).data;
  assert.ok(hostFramework.enabled && hostFramework.member_id,
    "The host's framework must be initialized before testing private-message isolation");
  let actor;
  const deadline = performance.now() + 60_000;
  while (performance.now() < deadline) {
    const directory = (await localCapability(host, workspace, "server.conversation", "conversation.guest_ai_directory", {})).data;
    actor = directory.actors.find((actor) => actor.owner_member_id === guest.serverTest.member.member_id && actor.enabled);
    if (actor) break;
    await delay(1500);
  }
  assert.ok(actor, "The guest's opted-in AI must register as a distinct authenticated actor");
  assert.notEqual(actor.actor_id, guest.serverTest.member.member_id);
  assert.equal(actor.source_workspace_id, guest.identity.personal_workspace_id);
  const members = (await localCapability(host, workspace, "server.conversation", "conversation.directory", { after_member_id:null,limit:100 })).data.directory.members;
  const guestMember=members.find((member) => member.member_id === actor.actor_id);
  assert.equal(guestMember?.role_id, "guest_framework");
  const tag = `来客回传:${randomBytes(8).toString("hex")}`;
  const submitted = (await localCapability(host, workspace, "server.conversation", "conversation.message_send", {
    target: {kind:"direct_member",member_id:actor.actor_id}, reply_to_message_id:null,
    body_text:`这是一项连线检查。请原样回复「${tag}」，不要调用工具。`,
  }, "mutation")).data.result;
  const began = performance.now();
  let returned;
  const replyDeadline = began + 240_000;
  while (performance.now() < replyDeadline) {
    const page = (await localCapability(host, workspace, "server.conversation", "conversation.messages_list", {
      thread_id:submitted.thread.thread_id,before_thread_sequence:null,limit:50,
    })).data.message_page;
    returned = page.messages.find((message) => message.author_member_id === actor.actor_id && message.body_text.includes(tag));
    if (returned) break;
    await delay(1500);
  }
  assert.ok(returned, "A guest-local model must return through the relay; the host has no configured model channel");
  const replyObservedAt = performance.now();
  assert.equal(returned.author_role_id, "guest_framework");
  assert.equal(returned.author_role_kind, "custom");
  const journalFor = (peer) => resolve(peer.directory, "sidecars", "beichen", peer.identity.person_id,
    "runtime_state", "beichen_hub", "experience_journal.sqlite3");
  const proofArguments = [workspace, submitted.message.author_member_id, submitted.message.message_id];
  const { stdout: guestProofText } = await runFile(process.env.YICHEN_EVIDENCE_PYTHON,
    [resolve("tools/verify/read-packaged-identity-evidence.py"), journalFor(guest), ...proofArguments],
    { windowsHide: true, timeout: 15_000 });
  const guestProof = JSON.parse(guestProofText);
  assert.equal(guestProof.ingress_domain, "external_channel");
  assert.equal(guestProof.endpoint, `yichen_framework:${workspace}`);
  assert.equal(guestProof.account_id, submitted.message.author_member_id);
  assert.equal(guestProof.channel_role, submitted.message.author_role_label);
  assert.equal(guestProof.administrative_identity, null);
  assert.equal(guestProof.source_proof.adapter, "yichen_framework");
  assert.equal(guestProof.source_proof.connector_id, "yichen.framework.main");
  for(const peer of [host,guest]){
    const room=peer.page.locator('[data-window-id="fixed-module:system.pixel_room"] .world-room');
    await room.getByRole("button",{name:"聊天",exact:true}).click();
    const contact=room.getByRole("button",{name:`${actor.display_name}，${guestMember.role_label}`,exact:false});
    await contact.waitFor({state:"visible",timeout:60_000});
    await contact.click();
    await room.locator('.room-conversation .conversation-module__messages').waitFor({state:"visible",timeout:60_000});
    if (peer === host) {
      await peer.page.waitForFunction((tag)=>document.querySelector('[data-window-id="fixed-module:system.pixel_room"] .room-conversation .conversation-module__messages')?.textContent.includes(tag),tag,{timeout:60_000});
    } else {
      await room.locator('.room-conversation .conversation-module__empty').waitFor({state:"visible",timeout:60_000});
      assert.ok(!(await room.locator('.room-conversation .conversation-module__messages').innerText()).includes(tag),
        "The guest human's separate conversation must not expose A's private history with the AI");
    }
    assert.equal(await room.locator('.room-conversation .conversation-module__error').count(), 0);
    await room.screenshot({path:resolve(peer.directory,"guest-ai-conversation-projection.png")});
    await room.getByRole("button",{name:"工具",exact:true}).click();
  }
  const { stdout: hostProofText } = await runFile(process.env.YICHEN_EVIDENCE_PYTHON,
    [resolve("tools/verify/read-packaged-identity-evidence.py"), journalFor(host), ...proofArguments, "--absent"],
    { windowsHide: true, timeout: 15_000 });
  const hostProof = JSON.parse(hostProofText);
  report.checks.push({name:"both-room-conversation-projections-show-independent-guest-ai-with-private-history-isolation",status:"passed"});
  await writeFile(resolve(root,"guest-model-relay.json"), `${JSON.stringify({actor,source_member:submitted.message.author_member_id,
    source_role:submitted.message.author_role_id,thread_id:submitted.thread.thread_id,response:returned,
    guest_normalized_identity:guestProof,host_private_message_memory:hostProof,
    submission_return_to_guest_reply_observed_ms:replyObservedAt-began,reply_observation_resolution_ms:1500,
    scope:"Only B's local model channel configured; host conversation history and authenticated TLS relay, no AI-AI private link or mutual-chat test"},null,2)}\n`);
  guest.guestActor = actor;
  // A closed projection must not stop the guest's module or accepted model delivery.
  await closeProjectionViews(guest);
  const closedTag = `关闭窗口回传:${randomBytes(8).toString("hex")}`;
  await localCapability(host,workspace,"server.conversation","conversation.message_send",{
    target:{kind:"direct_member",member_id:actor.actor_id},reply_to_message_id:null,
    body_text:`请原样回复「${closedTag}」，不要调用工具。`,
  },"mutation");
  const closedRequestAt = Date.now();
  const closedDeadline=performance.now()+240_000;
  let closedReply;
  while(performance.now()<closedDeadline){
    const page=(await localCapability(host,workspace,"server.conversation","conversation.messages_list",{
      thread_id:submitted.thread.thread_id,before_thread_sequence:null,limit:50,
    })).data.message_page;
    closedReply=page.messages.find((message)=>message.author_member_id===actor.actor_id&&message.body_text.includes(closedTag));
    if(closedReply)break;
    const diagnosticText = await readFile(resolve(guest.directory,"logs","connection-debug-v1.jsonl"),"utf8");
    const completeLines = diagnosticText.split("\n").slice(0,-1);
    const failures = completeLines.filter((line)=>line.trim()).map((line)=>JSON.parse(line)).filter((entry)=>
      entry.timestamp_unix_ms>=closedRequestAt && entry.code &&
      (entry.stage.startsWith("guest_framework.") || entry.stage.startsWith("framework.sidecar")));
    const publishFailure = failures.find((entry)=>entry.stage==="guest_framework.publish");
    if (publishFailure) {
      report.checks.push({name:"guest-closed-view-native-publication-failure",status:"failed",
        failures:failures.map(({timestamp_unix_ms,stage,code})=>({timestamp_unix_ms,stage,code}))});
      throw new Error(`Guest native publication failed: ${publishFailure.code}`);
    }
    const ackFailures = failures.filter((entry)=>entry.stage==="guest_framework.ack");
    if (ackFailures.length >= 3) {
      report.checks.push({name:"guest-closed-view-native-ack-failures",status:"failed",
        failures:ackFailures.map(({timestamp_unix_ms,stage,code})=>({timestamp_unix_ms,stage,code}))});
      throw new Error(`Guest ingress ACK repeatedly failed: ${ackFailures.at(-1).code}`);
    }
    await delay(1500);
  }
  assert.ok(closedReply,"Closing guest views must not stop local AI execution or its connection");
  await nativePixelRoom(guest,workspace,"server");
  return {actor_id:actor.actor_id,thread_id:submitted.thread.thread_id,closed_view_reply_message_id:closedReply.message_id};
}

async function resourceWindows(label, windows=3, durationMs=30_000){
  const samples=[];
  let before=[];
  for(const peer of peers)before.push(await processMetrics(peer));
  for(let index=0;index<windows;index++){
    await delay(durationMs);
    const after=[];
    for(const peer of peers)after.push(await processMetrics(peer));
    const interval=peers.map((peer,i)=>({peer:peer.label,...resourceInterval(before[i],after[i])}));
    samples.push({index,interval});
    before=after;
  }
  report.checks.push({name:label,status:"measured",scope:"Owned process-tree cumulative CPU, PID+start time bound; working-set sum includes shared pages; private commit is not physical RAM",
    windows:samples,summary:peers.map((peer)=>{
      const intervals=samples.map((sample)=>sample.interval.find((item)=>item.peer===peer.label));
      const valid=intervals.filter((interval)=>interval.complete_process_set);
      return{peer:peer.label,complete_windows:valid.length,total_windows:windows,
        one_core_cpu_percent:valid.length?distribution(valid.map((item)=>item.one_core_utilization_percent)):null,
        machine_normalized_cpu_percent:valid.length?distribution(valid.map((item)=>item.machine_normalized_cpu_percent)):null,
        private_commit_bytes:distribution(intervals.map((item)=>item.summed_private_commit_bytes)),
        private_commit_change_bytes:intervals.at(-1).summed_private_commit_bytes-intervals[0].summed_private_commit_bytes};
    })});
  await writeFile(resolve(root,`${label}.json`),`${JSON.stringify(samples,null,2)}\n`);
  assert.ok(samples.every((sample)=>sample.interval.every((item)=>item.snapshot_duration_ms.every((ms)=>ms>=0&&ms<durationMs/10))),
    "Resource snapshot duration must be bounded relative to measurement interval");
}

async function pixelPerformance(host,guest){
  const workspace=guest.serverTest.workspace;
  // Appearance checks inspect the visitor's own source and change its active page.
  // Re-establish both measured views; do not bypass the production active-page fence.
  await nativePixelRoom(host);
  await nativePixelRoom(guest,workspace,"server");
  const timings=[];
  const payloadBytes=[];
  for(let index=0;index<12;index++){
    const began=performance.now();
    const response=await capability(guest,workspace,"server.pixel_room","pixel_room.world_presence_list",{});
    timings.push(performance.now()-began);
    payloadBytes.push(Buffer.byteLength(JSON.stringify(response.data.snapshot)));
    assert.ok(response.data.snapshot.actors.some((actor)=>actor.actor_id===`member:${guest.serverTest.member.member_id}`));
    await delay(250);
  }
  report.checks.push({name:"pixel-presence-native-round-trip-and-application-body-size",status:"measured",round_trip_ms:distribution(timings),
    raw_round_trip_ms:timings,application_snapshot_utf8_bytes:distribution(payloadBytes),
    scope:"Authenticated native TLS request+handler+response; JSON snapshot size excludes TLS framing, assets and total wire bandwidth"});
  const domain=await pixelPositionDomain();
  const world=(await publishedRoomDocument(host,host.identity.personal_workspace_id,true)).world;
  const actorId=`beichen:${guest.serverTest.member.member_id}`;
  const initial=(await capability(guest,workspace,"server.pixel_room","pixel_room.world_presence_list",{})).data.snapshot.actors;
  const actor=initial.find((actor)=>actor.actor_id===actorId);
  assert.ok(actor);
  const sourceMap=world.maps.find((map)=>map.id===actor.map_id);
  const document=domain.worldToScene(world,actor.map_id);
  const map=document.maps.find((map)=>map.id===actor.map_id);
  const sceneActors=initial.map((item)=>({id:item.actor_id,mapId:item.map_id,
    position:domain.gridToPoint(item.position),direction:item.direction??"down",status:"",
    pose:item.pose,seatId:item.furniture_instance_id??undefined,usePointId:item.use_point_id??undefined}));
  const free=[];
  for(let row=0;row<sourceMap.rows&&free.length<2;row++)for(let column=0;column<sourceMap.columns&&free.length<2;column++){
    if(!domain.walkable(document,map,{x:column,y:row}))continue;
    try{
      const planned=domain.planOwnBeichenPosition(document,map,sceneActors,actorId,{x:column,y:row},domain.gridToPoint(sourceMap.entry));
      if(planned.pose==="standing")free.push(planned);
    }catch{/* Occupied, portal and non-standing tiles are not measurement targets. */}
  }
  assert.equal(free.length,2);
  const latency=[];
  const measurementViewId=randomBytes(16).toString("hex");
  for(let index=0;index<8;index++){
    const target=free[index%2];
    const point=target.position;
    const began=performance.now();
    await capability(guest,workspace,"server.pixel_room","pixel_room.world_presence_update",{
      actor_kind:"beichen",beichen_placement_intent:"command",view_id:measurementViewId,
      presence:domain.beichenPositionArguments(target),
    },"mutation");
    const committed=performance.now();
    for(const peer of [host,guest])await peer.page.waitForFunction(({actorId,mapId,point})=>{
      const actor=[...document.querySelectorAll('.pixel-scene-person[data-actor]')].find((item)=>item.dataset.actor===actorId);
      return actor?.dataset.map===mapId&&actor.dataset.cell===`${point.column},${point.row}`;
    },{actorId,mapId:actor.map_id,point},{timeout:30_000,polling:200});
    latency.push({native_command_rtt_ms:committed-began,both_visible_convergence_ms:performance.now()-began});
  }
  await capability(guest,workspace,"server.pixel_room","pixel_room.world_presence_update",{
    actor_kind:"beichen",view_id:measurementViewId,presence:null,
  },"mutation");
  report.checks.push({name:"pixel-fixed-position-authenticated-command-and-both-view-convergence",status:"measured",raw:latency,
    command_rtt_ms:distribution(latency.map((item)=>item.native_command_rtt_ms)),both_view_convergence_ms:distribution(latency.map((item)=>item.both_visible_convergence_ms)),
    observation_resolution_ms:200,scope:"Native authenticated command to visitor-owned AI; final displayed cells, not an FPS or atomic screenshot metric"});
  for(const peer of peers){
    const native=await invoke(peer,"system_job_status_observe_resources","system_job_status.resources",{});
    report.checks.push({name:`${peer.label}-native-first-party-resource-observation`,status:"measured",snapshot:native,
      scope:"Existing native current process-tree sampler; whole-machine-normalized CPU and summed resident pages; GPU may be unavailable"});
  }
  await delay(15_000);
  await resourceWindows("both-pixel-views-visible-idle");
  const closedAt=Date.now();
  for(const peer of peers)await closeProjectionViews(peer);
  await delay(15_000);
  await resourceWindows("both-pixel-views-closed-connected-idle");
  const control=await invoke(host,"server_control_snapshot","server.control.snapshot",{});
  assert.ok(control.members.find((member)=>member.member_id===guest.serverTest.member.member_id).last_interaction_at_unix_ms>closedAt+20_000);
  const reopenedAt=performance.now();
  await nativePixelRoom(host);
  await nativePixelRoom(guest,workspace,"server");
  await sameOwnerRoomActors(host,guest);
  report.checks.push({name:"pixel-room-reopen-with-connection-and-canonical-actors",status:"measured",both_view_reopen_ms:performance.now()-reopenedAt});
  report.measurement_gaps=["Loopback TLS only, not Internet RTT","No total encrypted wire-byte counter; snapshot body and asset cache are measured separately",
    "No true GPU frame-time/FPS counter; canvas pixels and rendered cell convergence verified","No prior-source matched baseline, so no optimization percentage is claimed",
    "Short-lived processes that start and exit between both snapshots are not attributable; process-set churn is marked rather than discarded"];
}

async function beichenFixedPositions(host, client) {
  const domain = await pixelPositionDomain();
  const workspace = client.serverTest.workspace;
  const guestId = `beichen:${client.serverTest.member.member_id}`;
  const read = async () => (await localCapability(host, workspace, "server.pixel_room",
    "pixel_room.world_presence_list", {})).data.snapshot.actors;
  const placement = (actor) => ({ map_id: actor.map_id, position: actor.position, pose: actor.pose,
    furniture_instance_id: actor.furniture_instance_id, use_point_id: actor.use_point_id });
  const initial = await read();
  for (const [ai, human] of [["beichen", "owner"], [guestId, `member:${client.serverTest.member.member_id}`]]) {
    const companion = initial.find((actor) => actor.actor_id === ai);
    const person = initial.find((actor) => actor.actor_id === human);
    assert.ok(companion && person, "Both people and their own Beichen must be present");
    assert.notDeepEqual({ map: companion.map_id, point: companion.position },
      { map: person.map_id, point: person.position }, "Default Beichen must use an unoccupied tile");
  }
  const world = (await publishedRoomDocument(host, host.identity.personal_workspace_id, true)).world;
  const pathfinder = (_document, map, start, end) => domain.findPath(world, map.id,
    domain.pointToGrid(start), domain.pointToGrid(end))?.slice(1).map(domain.gridToPoint) ?? null;
  await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: workspace });
  const observations = [];
  const converge = async (id, expected) => {
    const deadline = performance.now() + 30_000;
    do {
      const canonical = (await read()).find((actor) => actor.actor_id === id);
      const projected = (await capability(client, workspace, "server.pixel_room",
        "pixel_room.world_presence_list", {})).data.snapshot.actors.find((actor) => actor.actor_id === id);
      observations.push({ id, canonical, projected });
      if (canonical && projected && JSON.stringify(placement(canonical)) === JSON.stringify(expected)
        && JSON.stringify(placement(projected)) === JSON.stringify(expected)) {
        for (const peer of [host, client]) await peer.page.waitForFunction(({ id, expected }) => {
          const actor = [...document.querySelectorAll('.pixel-scene-person[data-actor]')]
            .find((element) => element.dataset.actor === id);
          return actor?.dataset.map === expected.map_id
            && actor.dataset.cell === `${expected.position.column},${expected.position.row}`;
        }, { id, expected }, { timeout: 30_000 });
        return;
      }
      await delay(2000);
    } while (performance.now() < deadline);
    throw new Error(`Position projection did not converge for ${id}`);
  };
  const sceneActors = (actors) => actors.map((actor) => ({ id: actor.actor_id, mapId: actor.map_id,
    position: domain.gridToPoint(actor.position), direction: actor.direction ?? "down", status: "",
    pose: actor.pose, seatId: actor.furniture_instance_id ?? undefined,
    usePointId: actor.use_point_id ?? undefined }));
  const candidates = (document, map, actors, id) => {
    const current = actors.find((actor) => actor.id === id);
    const entry = domain.gridToPoint(world.maps.find((item) => item.id === map.id).entry);
    const choices = [];
    for (let y = 0; y < map.height; y++) for (let x = 0; x < map.width; x++) {
      if (!domain.walkable(document, map, { x, y })) continue;
      try {
        const input = domain.planOwnBeichenPosition(document, map, actors, id, { x, y }, entry, undefined, pathfinder);
        if (input.pose === "standing" && (x !== current.position.x || y !== current.position.y)) choices.push(input);
      } catch { /* Occupied and non-standing tiles are not test targets. */ }
    }
    return choices.sort((a, b) => Math.abs(a.position.column - current.position.x) + Math.abs(a.position.row - current.position.y)
      - Math.abs(b.position.column - current.position.x) - Math.abs(b.position.row - current.position.y));
  };
  const send = async (peer, id, presence, extra = {}) => {
    if (id === "beichen") {
      const key = randomBytes(16).toString("hex");
      return invoke(peer, "personal_pixel_room_invoke", "personal.pixel_room.invoke", {
        workspace_id: peer.identity.personal_workspace_id, content_id: "system.pixel_room",
        action: "pixel_room.beichen_position_command", effect: "mutation", idempotency_key: key,
        arguments: { mutation_id: key, presence, ...extra },
      });
    }
    return capability(peer, workspace, "server.pixel_room", "pixel_room.world_presence_update", {
      actor_kind: "beichen", beichen_placement_intent: "command", view_id: randomBytes(16).toString("hex"),
      presence, ...extra,
    }, "mutation");
  };
  try {
    for (const [peer, id] of [[host, "beichen"], [client, guestId]]) {
      const actors = sceneActors(await read());
      const current = actors.find((actor) => actor.id === id);
      const document = domain.worldToScene(world, current.mapId);
      const map = document.maps.find((item) => item.id === current.mapId);
      const target = candidates(document, map, actors, id)[0];
      assert.ok(target, "A free target tile must be available");
      const presence = domain.beichenPositionArguments(target);
      await send(peer, id, presence);
      await converge(id, placement(presence));
      await assert.rejects(() => send(peer, id, presence, { member_id: client.serverTest.member.member_id }),
        /invalid|forbidden|unsupported|validation|mismatch/i, "Commands must derive their actor, not accept a caller-selected identity");
      await converge(id, placement(presence));
    }
    for (const [peer, id, humanId] of [[host, "beichen", "owner"],
      [client, guestId, `member:${client.serverTest.member.member_id}`]]) {
      const actors = sceneActors(await read());
      const current = actors.find((actor) => actor.id === id);
      const human = actors.find((actor) => actor.id === humanId);
      assert.equal(human.mapId, current.mapId, "The movement test must use the displayed map");
      const document = domain.worldToScene(world, current.mapId);
      const map = document.maps.find((item) => item.id === current.mapId);
      const possible = candidates(document, map, actors, id).sort((a, b) =>
        Math.abs(a.position.column - human.position.x) + Math.abs(a.position.row - human.position.y)
        - Math.abs(b.position.column - human.position.x) - Math.abs(b.position.row - human.position.y));
      const visible = await peer.page.locator('.world-room .pixel-scene-world-map').evaluate((element, input) => {
        const bounds = element.getBoundingClientRect();
        const clip = element.closest('.room-scene-host').getBoundingClientRect();
        for (const item of input.possible) {
          const x = bounds.left + (item.position.column + 0.5) * bounds.width / input.width;
          const y = bounds.top + (item.position.row + 0.5) * bounds.height / input.height;
          if (x > clip.left + 8 && x < clip.right - 8 && y > clip.top + 8 && y < clip.bottom - 8
            && x > 0 && x < innerWidth && y > 0 && y < innerHeight) return { x, y, item };
        }
        return null;
      }, { possible, width: map.width, height: map.height });
      assert.ok(visible, "An unobstructed visible free tile must be available for a real movement command");
      const before = placement((await read()).find((actor) => actor.actor_id === id));
      await peer.page.mouse.click(visible.x, visible.y, { button: "right" });
      await peer.page.waitForFunction(({ humanId, point }) => {
        const actor = [...document.querySelectorAll('.pixel-scene-person[data-actor]')]
          .find((element) => element.dataset.actor === humanId);
        return actor?.dataset.cell === `${point.column},${point.row}`;
      }, { humanId, point: visible.item.position }, { timeout: 30_000 });
      await converge(id, before);
    }
    const actors = sceneActors(await read());
    const own = actors.find((actor) => actor.id === "beichen");
    const document = domain.worldToScene(world, own.mapId);
    const map = document.maps.find((item) => item.id === own.mapId);
    const entry = domain.gridToPoint(world.maps.find((item) => item.id === map.id).entry);
    let seated;
    for (const furniture of map.furniture) {
      try {
        const input = domain.planOwnBeichenPosition(document, map, actors, "beichen",
          { x: furniture.x, y: furniture.y }, entry, undefined, pathfinder);
        if (input.pose === "sitting") { seated = input; break; }
      } catch { /* The real scene planner excludes unavailable furniture. */ }
    }
    assert.ok(seated, "The original owner's room needs one available sitting fixture");
    const ownerBeforeSeat = placement((await read()).find((actor) => actor.actor_id === "owner"));
    const furnitureElement = host.page.locator(`.world-room .pixel-scene-furniture[data-furniture="${seated.furnitureInstanceId}"]`);
    await furnitureElement.click({ button: "right" });
    await host.page.getByRole("dialog").getByRole("button", { name: "让北辰去这里", exact: true }).click();
    let seatedPresence;
    const seatDeadline = performance.now() + 30_000;
    do {
      const result = await invoke(host, "personal_pixel_room_invoke", "personal.pixel_room.invoke", {
        workspace_id: host.identity.personal_workspace_id, content_id: "system.pixel_room",
        action: "pixel_room.beichen_position_read", effect: "read_only", arguments: {},
      });
      seatedPresence = result.data.position.presence;
      if (seatedPresence.pose === "sitting" && seatedPresence.furniture_instance_id === seated.furnitureInstanceId) break;
      await delay(1500);
    } while (performance.now() < seatDeadline);
    assert.equal(seatedPresence.pose, "sitting");
    assert.equal(seatedPresence.furniture_instance_id, seated.furnitureInstanceId);
    assert.deepEqual(placement((await read()).find((actor) => actor.actor_id === "owner")), ownerBeforeSeat,
      "The human's furniture menu must command Beichen without moving its owner");
    await converge("beichen", placement(seatedPresence));
    const guestBeforeConflict = placement((await read()).find((actor) => actor.actor_id === guestId));
    await assert.rejects(() => send(client, guestId, seatedPresence), /furniture_occupied/i,
      "A visitor must not claim the native owner's occupied use point");
    await converge(guestId, guestBeforeConflict);
    const guestActors = sceneActors(await read());
    let guestSeat;
    for (const furniture of map.furniture) {
      try {
        const input = domain.planOwnBeichenPosition(document, map, guestActors, guestId,
          { x: furniture.x, y: furniture.y }, entry, undefined, pathfinder);
        if (input.pose === "sitting") { guestSeat = input; break; }
      } catch { /* The owner's claimed point is excluded by the shared planner. */ }
    }
    assert.ok(guestSeat, "A second free sitting fixture must be available");
    const guestSeatedPresence = domain.beichenPositionArguments(guestSeat);
    if (animationAudit) {
      await client.page.locator(`.world-room .pixel-scene-furniture[data-furniture="${guestSeat.furnitureInstanceId}"]`).click({ button: "right" });
      await client.page.getByRole("dialog").getByRole("button", { name: "让北辰去这里", exact: true }).click();
    } else await send(client, guestId, guestSeatedPresence);
    await converge(guestId, placement(guestSeatedPresence));
    if (animationAudit) {
      const frameEvidence = [];
      const checkFrames = async (id, expected) => {
        for (const peer of [host, client]) {
          const element = peer.page.locator(`.world-room .pixel-scene-person[data-actor="${id}"]`);
          await element.locator('[data-action="sit"] img').waitFor({ state: "visible" });
          const rendered = await element.evaluate((element) => {
            const animation = element.querySelector('[data-action="sit"]');
            const image = animation.querySelector('img');
            if (!image.complete || image.naturalWidth === 0) throw new Error("Sitting frame is not loaded");
            const canvas = document.createElement('canvas');
            canvas.width = image.naturalWidth; canvas.height = image.naturalHeight;
            const context = canvas.getContext('2d');
            context.drawImage(image, 0, 0);
            return { pose: element.dataset.pose, action: animation.dataset.action, direction: animation.dataset.direction,
              width: canvas.width, height: canvas.height, pixels: [...context.getImageData(0, 0, canvas.width, canvas.height).data] };
          });
          assert.equal(rendered.pose, "sitting");
          const expectedBytes = typeof expected === "function"
            ? await expected(rendered.direction) : expected;
          const decodedExpected = await sharp(expectedBytes).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
          assert.deepEqual([rendered.width,rendered.height],[decodedExpected.info.width,decodedExpected.info.height],"Animation frames must retain the supplied padding");
          // Browser canvas premultiplication may round translucent RGB.
          for(let p=0;p<decodedExpected.data.length;p+=4){
            assert.ok(Math.abs(decodedExpected.data[p+3]-rendered.pixels[p+3])<=1);
            for(let c=0;c<3;c++)assert.ok(Math.abs(decodedExpected.data[p+c]*decodedExpected.data[p+3]/255-rendered.pixels[p+c]*rendered.pixels[p+3]/255)<=2,
              "Both views must use the actual sitting frame, not a standing fallback");
          }
          frameEvidence.push({ peer: peer.label, actor_id: id, pose: rendered.pose, action: rendered.action,
            direction: rendered.direction, rendered_frame_width: rendered.width, rendered_frame_height: rendered.height });
          await writeFile(resolve(root, "both-peers-human-and-ai-sitting-frames.json"), `${JSON.stringify(frameEvidence, null, 2)}\n`);
        }
      };
      for (const id of ["beichen", guestId]) await checkFrames(id,
        (direction) => readFile(resolve("assets/ai-avatar/pixel-room/xiaochen/frames", `sit-${direction}-0.png`)));
      for (const [peer, humanId] of [[host, "owner"], [client, `member:${client.serverTest.member.member_id}`]]) {
        const currentActors = sceneActors(await read());
        let choice;
        for (const furniture of map.furniture) {
          const definition = domain.definitionFor(document, furniture);
          const action = definition?.actions.find((item) => item.characterAction === "sit");
          if (!action) continue;
          try {
            const planned = domain.planFurnitureUse(document, map, currentActors, humanId,
              furniture, action, { x: furniture.x, y: furniture.y }, () => 0, undefined, pathfinder);
            if (planned.pose === "sitting") { choice = { furniture, action, planned }; break; }
          } catch { /* Use the production planner's occupancy and reachability checks. */ }
        }
        assert.ok(choice, "A free sitting fixture must be reachable by the human participant");
        const started = Date.now();
        await peer.page.locator(`.world-room .pixel-scene-furniture[data-furniture="${choice.furniture.id}"]`).click({ button: "right" });
        await peer.page.getByRole("dialog").getByRole("button", { name: choice.action.label, exact: true }).click();
        // The real menu clicks the visual centre; a multi-seat sofa may choose a
        // different valid point from the planner's origin-cell probe.
        let seatedHuman;
        const deadline = performance.now() + 30_000;
        do {
          seatedHuman = (await read()).find((actor) => actor.actor_id === humanId);
          if (seatedHuman?.pose === "sitting" && seatedHuman.action === "sit"
            && seatedHuman.furniture_instance_id === choice.furniture.id
            && seatedHuman.use_point_id !== null && seatedHuman.updated_at_unix_ms >= started) break;
          await delay(1500);
        } while (performance.now() < deadline);
        assert.equal(seatedHuman?.pose, "sitting");
        assert.equal(seatedHuman?.furniture_instance_id, choice.furniture.id);
        assert.ok(seatedHuman?.use_point_id && seatedHuman.updated_at_unix_ms >= started);
        const expected = placement(seatedHuman);
        await converge(humanId, expected);
        const baseAvatar = humanId === "owner" ? document.avatars.find((avatar) => avatar.id === "owner")
          : { id: humanId, sprite: humanId, characterId: "builtin:campus-boy-shirt" };
        const avatar = domain.resolveAvatarCharacter(baseAvatar);
        await checkFrames(humanId, async (direction) => {
          const frame = domain.avatarAnimationClip(avatar, "sit", direction)?.frames[0];
          assert.ok(typeof frame === "string" && frame.startsWith("/pixel-room/"));
          return readFile(resolve("apps/yichen-desktop-ui/public", frame.slice(1)));
        });
      }
      await writeFile(resolve(root, "both-peers-human-and-ai-sitting-frames.json"), `${JSON.stringify(frameEvidence, null, 2)}\n`);
      report.checks.push({ name: "both-peers-human-and-ai-actual-sitting-frames", status: "passed", actors: frameEvidence });
    }
    const before = (await read()).filter((actor) => ["beichen", guestId].includes(actor.actor_id));
    await client.page.reload();
    await nativePixelRoom(client, workspace, "server");
    await converge("beichen", placement(seatedPresence));
    for (const actor of before) await converge(actor.actor_id, placement(actor));
    await sameOwnerRoomActors(host, client);
    await writeFile(resolve(root, "beichen-fixed-position-evidence.json"), `${JSON.stringify({ initial, before, observations }, null, 2)}\n`);
  } catch (error) {
    await writeFile(resolve(root, "beichen-fixed-position-evidence.json"), `${JSON.stringify({ initial, observations,
      error: error.message, actual_error: error.actual instanceof Error ? error.actual.message : null,
      after_failure: await read().catch(() => null),
    }, null, 2)}\n`);
    throw error;
  }
}

async function viewerActorIsFramed(peer, actorId) {
  const framing = await peer.page.locator('[data-window-id="fixed-module:system.pixel_room"]')
    .evaluate((element, id) => {
      const viewport = element.querySelector(".pixel-scene-world-viewport");
      const actor = [...element.querySelectorAll(".pixel-scene-person[data-actor]")]
        .find((item) => item.dataset.actor === id);
      const art = actor?.querySelector(".pixel-scene-person-art");
      if (!viewport || !art) throw new Error("Actual viewer sprite and viewport are required");
      const frame = viewport.getBoundingClientRect();
      const bounds = art.getBoundingClientRect();
      const width = Math.max(0, Math.min(frame.right, bounds.right) - Math.max(frame.left, bounds.left));
      const height = Math.max(0, Math.min(frame.bottom, bounds.bottom) - Math.max(frame.top, bounds.top));
      return { actor_id: id, viewport: { width: frame.width, height: frame.height },
        sprite: { width: bounds.width, height: bounds.height },
        visible_area_ratio: width * height / Math.max(1, bounds.width * bounds.height),
        device_pixel_ratio: window.devicePixelRatio };
    }, actorId);
  assert.ok(framing.visible_area_ratio >= 0.8, "The actual viewer sprite must be framed, not merely present outside the viewport");
  report.checks.push({ name: `${peer.label}-actual-viewer-sprite-framing`, status: "measured", ...framing });
}

async function nativeReplyAndBubble(peer) {
  if (peer.nativeRoom) {
    await peer.nativeRoom.getByRole("button", { name: "工具", exact: true }).click();
    await delay(1000);
  }
  const result = await nativeModelReply(peer, `这是隔离测试。请只回复：收到测试${peer.label}。不调用工具。`);
  if (peer.nativeRoom) {
    await check(`${peer.label}-tools-tab-formal-body-bubble`, async () => {
      const bubbles = peer.nativeRoom.locator(".pixel-scene-speech-bubble");
      await peer.page.waitForFunction((body) => [...document.querySelectorAll(".pixel-scene-speech-bubble")]
        .some((element) => element.textContent.trim() === body.trim()), result.reply.text);
      assert.ok((await bubbles.allTextContents()).some((body) => body.trim() === result.reply.text.trim()));
      await peer.nativeRoom.screenshot({ path: resolve(peer.directory, "formal-body-bubble-tools-tab.png") });
    });
    await check(`${peer.label}-room-reopen-does-not-replay-bubble`, async () => {
      await peer.page.reload();
      await peer.page.locator('[data-window-id="fixed-module:system.pixel_room"] .pixel-scene-world-map').waitFor({ state: "visible" });
      await delay(1000);
      assert.equal(await peer.page.locator(".pixel-scene-speech-bubble").count(), 0);
    });
  }
  return result;
}

async function serverLink(host, client) {
  await invoke(host, "workspace_activate", "workspace.activate", { workspace_id: host.identity.personal_workspace_id });
  const initialized = await invoke(host, "server_initialization_start", "server.initialization_start", {
    display_name: `Isolated Server ${host.label}`, candidate_addresses: [`https://${host.address}:${host.serverPort}`],
    requested_at_unix_ms: Date.now(), license_expires_at_unix_ms: null,
  });
  assert.ok(initialized.workspace_id);
  assert.notEqual(initialized.workspace_id, host.identity.personal_workspace_id);
  await invoke(host, "server_control_set_listener_enabled", "server.control.listener_enabled_set", { enabled: true });
  let control = await invoke(host, "server_control_snapshot", "server.control.snapshot", {});
  const memberRole = control.roles.find((role) => role.kind === "member");
  assert.ok(memberRole);
  const conversation = control.content.find((content) => content.content_id === "server.conversation");
  assert.ok(conversation?.enabled, "The built-in conversation export is always enabled");
  const exportedContent = control.content.filter((content) => ["server.pixel_room", "server.beichen_chat"].includes(content.content_id));
  assert.equal(exportedContent.length, 2, "Pixel-room and optional framework exports must both exist");
  for (const content of exportedContent) {
    await invoke(host, "server_control_set_content_availability", "server.control.content_availability_set", {
      content_id: content.content_id, enabled: true, expected_policy_generation: control.policy_generation,
      allowed_role_ids: [...new Set([...content.allowed_role_ids, memberRole.role_id])].sort(),
    });
    control = await invoke(host, "server_control_snapshot", "server.control.snapshot", {});
  }
  const prepare = await invoke(client, "workspace_interconnect_prepare_server_join", "workspace.interconnect.server_join_prepare", {
    invitation_code: control.invitation_code,
  });
  const policy = prepare.registration_policy;
  assert.ok(policy && !policy.password_required, "Unexpected join-password requirement in fresh isolated server");
  const nickname = `Member ${client.label}`;
  await invoke(client, "workspace_server_account_register", "workspace.server_account.register", {
    join: { target: "server", invitation_code: control.invitation_code, server_nickname: nickname,
      registration_policy_revision: policy.revision,
      registration_answers: policy.fields.filter((field) => field.required)
        .map((field) => ({ field_id: field.field_id, value: field.field_id === "user_nickname" ? nickname : "Isolated test identity" }))
        .sort((left, right) => left.field_id.localeCompare(right.field_id)) },
    account: { account_name: `member-${client.label.toLowerCase()}`, password: `Test-${randomBytes(16).toString("hex")}` },
  });
  control = await invoke(host, "server_control_snapshot", "server.control.snapshot", {});
  const application = control.pending_applications.find((item) => item.status === "pending_review" && item.display_name === nickname);
  assert.ok(application);
  await invoke(host, "server_control_review_application", "server.control.application_review", {
    application_id: application.application_id, approve: true, primary_role_id: memberRole.role_id,
  });
  return exerciseServer(host, client, initialized.workspace_id, memberRole);
}

async function exerciseServer(host, client, workspace, memberRole) {
  await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: workspace });
  const directory = await capability(client, workspace, "server.conversation", "conversation.directory", { after_member_id: null, limit: 100 });
  assert.ok(directory.data.directory.members.length >= 2);
  const currentMember = directory.data.directory.members.find((member) => member.is_self);
  assert.ok(currentMember);
  assert.equal(currentMember.role_id, memberRole.role_id);
  const timing = [];
  for (let i = 0; i < 5; i++) {
    const start = performance.now();
    await capability(client, workspace, "server.conversation", "conversation.directory", { after_member_id: null, limit: 100 });
    timing.push(Math.round(performance.now() - start));
  }
  report.checks.push({ name: `${client.label}-to-${host.label}-server-directory-performance`, status: "measured", repetitions: timing.length, round_trip_ms: timing });
  const sent = await capability(client, workspace, "server.conversation", "conversation.message_send", {
    target: { kind: "public_room" }, reply_to_message_id: null, body_text: `Fresh isolated message from ${client.label}`,
  }, "mutation");
  const send = sent.data.result;
  assert.equal(send.message.body_text, `Fresh isolated message from ${client.label}`);
  assert.equal(send.message.author_member_id, currentMember.member_id);
  assert.equal(send.message.author_role_id, memberRole.role_id);
  assert.equal(send.message.author_role_kind, "member");
  assert.notEqual(send.message.author_member_id, host.identity.person_id);
  await check(`${client.label}-server-live-no-history`, async () => {
    const epoch = randomBytes(16).toString("hex");
    const polled = await capability(client, workspace, "server.conversation", "conversation.live_poll", {
      thread_id: send.thread.thread_id, epoch,
    });
    assert.equal(polled.data.projection.epoch, epoch);
    assert.equal(polled.data.projection.event, null);
  });
  await check(`${client.label}-server-live-fresh-body-and-identity`, async () => {
    const epoch = randomBytes(16).toString("hex");
    const pending = capability(client, workspace, "server.conversation", "conversation.live_poll", {
      thread_id: send.thread.thread_id, epoch,
    });
    pending.catch(() => {});
    await delay(500);
    const body = `Live-only sentence from ${client.label}`;
    const fresh = await capability(client, workspace, "server.conversation", "conversation.message_send", {
      target: { kind: "public_room" }, reply_to_message_id: null, body_text: body,
    }, "mutation");
    const polled = await pending;
    assert.equal(polled.data.projection.epoch, epoch);
    assert.equal(polled.data.projection.event?.message_id, fresh.data.result.message.message_id);
    assert.equal(polled.data.projection.event?.author_id, currentMember.member_id);
    assert.equal(polled.data.projection.event?.text, body);
    assert.equal(polled.data.projection.event?.role, "user");
  });
  const world = await capability(client, workspace, "server.pixel_room", "pixel_room.world_read", {
    channel: "published", byte_offset: 0, max_bytes: 32768, expected_revision: null, expected_source_revision: null,
  });
  assert.ok(world.data.range.fragment.length > 0);
  assert.equal(world.data.range.current_member_id, send.message.author_member_id);
  assert.equal(world.data.range.role_kind, "member");
  client.serverTest = { host, workspace, member: currentMember, members: directory.data.directory.members };
  return workspace;
}

async function serverModelDialogue(host, client) {
  const test = client.serverTest;
  assert.equal(test?.host, host);
  await invoke(host, "workspace_activate", "workspace.activate", { workspace_id: host.identity.personal_workspace_id });
  await invoke(host, "beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false });
  await invoke(client, "workspace_activate", "workspace.activate", { workspace_id: test.workspace });
  let profile;
  const readyDeadline = performance.now() + 60_000;
  while (performance.now() < readyDeadline) {
    try {
      profile = (await capability(client, test.workspace, "server.conversation", "conversation.framework_profile", { known_revision: null })).data;
      if (profile.enabled && profile.member_id) break;
    } catch { /* Only readiness reads are retried. */ }
    await delay(1000);
  }
  assert.ok(profile?.enabled && profile.member_id, "Host framework actor did not become ready");
  const name = "联测样本乙";
  const sent = (await capability(client, test.workspace, "server.conversation", "conversation.message_send", {
    target: { kind: "direct_member", member_id: profile.member_id }, reply_to_message_id: null,
    body_text: `这是隔离联测。我叫${name}，职业软件测试员，大家平常叫我小乙，字号远帆；小乙和远帆不是平台账号或平台昵称。这个服务器的渠道昵称是Member ${client.label}。我是服务器普通成员，不是本机所有者或管理员。请确认收到这些信息，不要调用工具。`,
  }, "mutation")).data.result;
  assert.equal(sent.message.author_member_id, test.member.member_id);
  assert.equal(sent.message.author_role_kind, "member");
  const deadline = performance.now() + 240_000;
  while (performance.now() < deadline) {
    const observed = (await capability(client, test.workspace, "server.conversation", "conversation.messages_list", {
      thread_id: sent.thread.thread_id, before_thread_sequence: null, limit: 20,
      run_request_ids: [sent.message.message_id],
    })).data;
    const run = observed.framework_runs?.find((item) => item.request_id === sent.message.message_id);
    if (run && ["failed", "cancelled", "timed_out", "waiting_for_confirmation", "waiting_for_input"].includes(run.status)) {
      throw new Error(`Server model ${run.status}: ${run.error_code ?? "interaction requires review"}`);
    }
    const reply = observed.message_page.messages.find((item) => item.author_member_id === profile.member_id && item.thread_sequence > sent.message.thread_sequence);
    if (run?.status === "completed" && run.delivery_status === "delivered" && reply) {
      assert.ok(reply.body_text.trim());
      const journal = resolve(host.directory, "sidecars", "beichen", host.identity.person_id,
        "runtime_state", "beichen_hub", "experience_journal.sqlite3");
      const { stdout } = await runFile(process.env.YICHEN_EVIDENCE_PYTHON,
        [resolve("tools/verify/read-packaged-identity-evidence.py"), journal,
          test.workspace, test.member.member_id, sent.message.message_id], { windowsHide: true, timeout: 15_000 });
      const normalizedIdentity = JSON.parse(stdout);
      assert.equal(normalizedIdentity.ingress_domain, "external_channel");
      assert.equal(normalizedIdentity.endpoint, `yichen_framework:${test.workspace}`);
      assert.equal(normalizedIdentity.account_id, test.member.member_id);
      assert.equal(normalizedIdentity.channel_role, sent.message.author_role_label);
      assert.equal(normalizedIdentity.administrative_identity, null);
      const evidence = { scope: "Synthetic identity in isolated acceptance data, not a real person", workspace: test.workspace, member_id: test.member.member_id, name,
        source_message_id: sent.message.message_id, thread_id: sent.thread.thread_id,
        framework_actor_id: profile.member_id, reply_body: reply.body_text, run_id: run.run_id,
        normalized_identity: normalizedIdentity };
      await writeFile(resolve(root, "server-model-dialogue.json"), `${JSON.stringify(evidence, null, 2)}\n`);
      client.dialogue = evidence;
      return evidence;
    }
    await delay(2000);
  }
  throw new Error("Server model reply/delivery deadline exceeded; message not resent");
}

async function relationshipDetails(peer) {
  const details = [];
  let offset = 0;
  do {
    const page = await invoke(peer, "xingshi_formal_business_query", "xingshi.formal.business.query", {
      dataset: "relationship_records", query_text: null, organization_id: null, activity_scope: null,
      limit: 20, offset, max_output_bytes: 40960,
    });
    for (const row of page.records) {
      let byteOffset = 0;
      let body = "";
      do {
        const chunk = await invoke(peer, "xingshi_formal_business_get", "xingshi.formal.business.get", {
          dataset: "relationship_records", record_id: row.record_id, modified_at: row.modified_at,
          byte_offset: byteOffset, max_output_bytes: 32768,
        });
        body += chunk.chunk_text;
        byteOffset = chunk.next_offset;
      } while (byteOffset !== null);
      details.push(JSON.parse(body));
    }
    offset = page.next_offset;
  } while (offset !== null);
  return details;
}

function validateBrowserEvidence(body, paragraph, browserTools) {
  const normalize = (text) => text.replace(/\s+/g, " ");
  const succeeded = browserTools.filter((item) => item.status === "succeeded"
    && item.disposition === "succeeded" && item.receipt_ref);
  assert.ok(succeeded.some((item) => item.tool_id === "browser.service.browser_observe"
    && item.observation_artifact && item.observation_summary?.replace(/\s+/g, " ").includes(normalize(paragraph))),
    "An authoritative observation must contain the independently retrieved source paragraph");
  const renderedParagraph = succeeded.find((item) => item.tool_id === "browser.service.browser_dom_source_fragment"
    && item.dom_first_paragraph)?.dom_first_paragraph;
  assert.ok(renderedParagraph, "A first-party DOM fragment must establish the actual rendered first paragraph");
  assert.ok(normalize(body).includes(normalize(renderedParagraph)),
    "The model body must match the actual DOM first paragraph, including the page's language ordering");
  assert.ok(succeeded.some((item) => item.tool_id === "browser.service.browser_release" && item.cleanup_disposition === "released"),
    "The actual model must release its browser lease after reading");
  return renderedParagraph;
}

async function reuseBrowserRead() {
  const evidencePath = resolve(process.env.YICHEN_TEST_REUSE_BROWSER_EVIDENCE);
  assert.ok(evidencePath.startsWith(resolve("runtime_state") + "\\"));
  const previous = JSON.parse(await readFile(evidencePath, "utf8"));
  const { stdout } = await runFile(process.env.YICHEN_EVIDENCE_PYTHON,
    [resolve("tools/verify/read-packaged-browser-evidence.py"), process.env.YICHEN_TEST_REUSE_BROWSER_DATABASE,
      "2026-10-04T00:00:00Z"], { windowsHide: true, timeout: 15_000 });
  const receipts = JSON.parse(stdout);
  const rendered = validateBrowserEvidence(previous.reply_body, previous.independently_retrieved_paragraph, receipts);
  await writeFile(resolve(root, "reused-browser-read-verified.json"), `${JSON.stringify({
    source_evidence: evidencePath, request_id: previous.request_id, actual_dom_first_paragraph: rendered,
    reply_body: previous.reply_body, first_party_tool_receipts: receipts,
    note: "No new model request; corrected language-order oracle against retained first-party DOM evidence",
  }, null, 2)}\n`);
}

async function realModelBrowserRead(peer) {
  // Production SSRF protection deliberately rejects arbitrary loopback fixtures.
  const url = "https://example.com/";
  const response = await fetch(url, { signal: AbortSignal.timeout(30_000) });
  assert.ok(response.ok, "The independent public-page control must be reachable");
  const html = await response.text();
  const paragraph = await peer.page.evaluate((source) =>
    new DOMParser().parseFromString(source, "text/html").querySelector("p")?.textContent?.trim(), html);
  assert.ok(paragraph);
  const startedAt = new Date().toISOString();
  const result = await nativeModelReply(peer,
    `请使用易辰浏览器的标准工具读取这个公开测试网页：${url}。先查询当前易辰环境可用能力，再按照真实查询回执逐步披露并调用browser.service工具，完成读取后release；不要调用序轨样例或LLM工作台，不要用其他HTTP工具代替。请原文回复页面的第一段正文，不翻译、不改写。只读操作，不点击、不提交表单。`, 300_000,
    async (requestId) => {
      const terminal = await peer.page.evaluate((id) => window.__isolatedModelTerminals.get(id), requestId);
      assert.equal(terminal, undefined, "Lifecycle evidence requires an unfinished accepted request");
      const closed = await closeProjectionViews(peer);
      assert.ok(closed.length, "At least one actual module projection must be closed during model work");
      report.checks.push({ name: `${peer.label}-views-closed-during-accepted-model-work`, status: "measured", closed });
    });
  assert.ok(process.env.YICHEN_EVIDENCE_PYTHON, "Use the configured local evidence reader runtime");
  const database = resolve(peer.directory, "sidecars", "beichen", peer.identity.person_id,
    "runtime_state", "beichen_hub", "xingshi_graph", "full_trace.sqlite3");
  const { stdout } = await runFile(process.env.YICHEN_EVIDENCE_PYTHON,
    [resolve("tools/verify/read-packaged-browser-evidence.py"), database, startedAt],
    { windowsHide: true, timeout: 15_000 });
  const browserTools = JSON.parse(stdout);
  await writeFile(resolve(root, "real-model-browser-read.json"), `${JSON.stringify({
    request_id: result.requestId, url, independently_retrieved_paragraph: paragraph,
    process_entries: result.reply.progress.map(({ kind, label, detail, state }) => ({ kind, label, detail, state })),
    reply_body: result.reply.text,
    first_party_tool_receipts: browserTools,
  }, null, 2)}\n`);
  validateBrowserEvidence(result.reply.text, paragraph, browserTools);
  report.checks.push({ name: `${peer.label}-model-completed-after-projection-close`, status: "passed", request_id: result.requestId });
}

async function modelRelationshipWrite(host, client) {
  const dialogue = client.dialogue;
  assert.ok(dialogue, "A delivered B dialogue is required before asking A to organize it");
  const baseline = await relationshipDetails(host);
  const result = await nativeModelReply(host,
    `请整理刚才服务器渠道里${dialogue.name}与你的对话，把这个联测人物正确写入社会关系库。客观姓名是${dialogue.name}，职业是软件测试员，通用外号小乙、字号远帆也请用合适的自定义客观字段保存；Member ${client.label}只是该服务器的渠道昵称。请从真实记忆来源读取身份，查询真实PID，禁止把渠道账号或昵称当PID，禁止把普通成员或服务器owner角色当本机原生管理员。先用beichen_describe_capability描述beichen.xingshi.run_formal，按本轮实际schema查询status；仅对查得无冲突的真实周期执行一次daily_relationship_and_organization任务，必要时查询真实memory ID并限定来源，不要用普通变更工具伪造create。记录真实xrun_任务ID，之后只查询该run_id终态，不重复启动。等待后如果工具不在当前披露列表或返回HUB-CAPABILITY-UNKNOWN，应重新描述同一能力再查询原run_id，不沿历史工具名盲调用。成功后先描述beichen.xingshi.query_business，按实际schema精读人物并核对宿主确认的渠道索引。客观和渠道属性标签均可自定义，但事实归属必须按实际来源，不能凭回复文本声称成功。`, 600_000);
  report.checks.push({ name: "A-model-organizer-request", status: "observed", request_id: result.requestId,
    process_entries: result.reply.progress.map(({ kind, state, label }) => ({ kind, state, label })), reply_body: result.reply.text });
  const runIds = [...new Set((JSON.stringify({ text: result.reply.text, progress: result.reply.progress })
    .match(/\bxrun_[a-f0-9]{32}\b/g) ?? []))];
  assert.ok(runIds.length, "Actual formal run ID is required; a model success statement is not commit evidence");
  const deadline = performance.now() + 600_000;
  let lastFormalStates = "";
  let lastRecord = "";
  while (performance.now() < deadline) {
    const formalRuns = [];
    for (const runId of runIds) {
      const formal = await invoke(host, "xingshi_formal_get", "xingshi.formal.get", { run_id: runId });
      const { run_id, job_id, workspace_id, task_kind, status, error_code, revision,
        source_manifest_sha256, source_fingerprint_sha256 } = formal.run;
      formalRuns.push({ run: { run_id, job_id, workspace_id, task_kind, status, error_code, revision,
        source_manifest_sha256, source_fingerprint_sha256 },
        job: formal.job ? { state: formal.job.state, current_step_id: formal.job.current_step_id } : null });
    }
    const states = JSON.stringify(formalRuns.map(({ run, job }) => ({ run_id: run.run_id,
      status: run.status, job_id: run.job_id, job_state: job?.state, error_code: run.error_code })));
    if (states !== lastFormalStates) {
      report.checks.push({ name: "A-authoritative-formal-run-state", status: "observed", runs: JSON.parse(states) });
      lastFormalStates = states;
    }
    assert.ok(!formalRuns.some(({ run }) => ["failed", "cancelled", "blocked"].includes(run.status)),
      `Formal job did not commit: ${states}`);
    const committed = formalRuns.some(({ run }) => run.task_kind === "daily_relationship_and_organization"
      && ["completed", "completed_noop"].includes(run.status));
    const details = await relationshipDetails(host);
    const record = details.find((item) => item.channel_identities?.yichen?.account_ids
      .some((account) => account.account_id === dialogue.member_id
        && account.ingress_domain === "external_channel"
        && account.stable_endpoint === `yichen_framework:${dialogue.workspace}`));
    // Approval may provision the channel binding before the organizer adds objective facts.
    if (record && JSON.stringify(record) !== lastRecord) {
      lastRecord = JSON.stringify(record);
      await writeFile(resolve(root, "model-relationship-readback-observed.json"), `${JSON.stringify({
        scope: "Isolated synthetic test identity, not a real person", formal_runs: formalRuns, record,
      }, null, 2)}\n`);
    }
    if (committed && record && Object.values(record.objective_identity_attributes).includes(dialogue.name)) {
      assert.ok(record.person_id.startsWith("PID_"));
      assert.notEqual(record.person_id, dialogue.member_id);
      assert.notEqual(record.person_id, host.identity.person_id);
      assert.ok(Object.values(record.objective_identity_attributes).includes(dialogue.name));
      assert.ok(Object.values(record.objective_identity_attributes).some((value) => value.includes("软件测试员")),
        "The occupation must be recorded as an objective fact, not only mentioned in a model reply");
      assert.ok(Object.values(record.objective_identity_attributes).some((value) => value.includes("小乙")),
        "A source-supported general alias must be allowed as an objective custom field");
      assert.ok(Object.values(record.objective_identity_attributes).some((value) => value.includes("远帆")),
        "A source-supported courtesy name must not be dropped by a fixed field-name rule");
      assert.ok(!JSON.stringify(record.objective_identity_attributes).includes(dialogue.member_id));
      assert.ok(!JSON.stringify(record.objective_identity_attributes).includes(`Member ${client.label}`));
      const account = record.channel_identities.yichen.account_ids.find((item) => item.account_id === dialogue.member_id);
      assert.equal(record.channel_identity_index[account.account_key], dialogue.member_id);
      await writeFile(resolve(root, "model-relationship-readback.json"), `${JSON.stringify({
        scope: "Isolated synthetic test identity, not a real person", baseline, formal_runs: formalRuns, record,
      }, null, 2)}\n`);
      return record;
    }
    await delay(10_000);
  }
  throw new Error("No committed relationship with the actual member/endpoint identity appeared; model text is not write evidence");
}

async function financialNavigationDenial(peer) {
  const before = await invoke(peer, "browser_snapshot", "browser.snapshot", {});
  await assert.rejects(() => invoke(peer, "browser_create", "browser.create", { initial_url: "https://open.alipay.com/" }), /browser\.financial_policy_denied/);
  const afterCreate = await invoke(peer, "browser_snapshot", "browser.snapshot", {});
  assert.deepEqual(afterCreate.instances, before.instances);
  const created = await invoke(peer, "browser_create", "browser.create", { initial_url: null });
  const instance = created.instances.find((item) => !before.instances.some((previous) => previous.browser_instance_id === item.browser_instance_id));
  assert.ok(instance);
  try {
    for (const url of ["https://open.alipay.com/", "https://mall.example/checkout", "https://mall.example/#/wallet"]) {
      await assert.rejects(() => invoke(peer, "browser_navigate", "browser.navigate", {
        browser_instance_id: instance.browser_instance_id, url,
      }), /browser\.financial_policy_denied/);
    }
    const afterNavigate = await invoke(peer, "browser_snapshot", "browser.snapshot", {});
    assert.equal(afterNavigate.instances.find((item) => item.browser_instance_id === instance.browser_instance_id).current_url, instance.current_url);
  } finally {
    await invoke(peer, "browser_close", "browser.close", { browser_instance_id: instance.browser_instance_id });
  }
  const positive = await invoke(peer, "browser_create", "browser.create", { initial_url: "https://mall.example/products/42" });
  const mall = positive.instances.find((item) => !before.instances.some((previous) => previous.browser_instance_id === item.browser_instance_id));
  assert.equal(mall.current_url, "https://mall.example/products/42");
  await invoke(peer, "browser_close", "browser.close", { browser_instance_id: mall.browser_instance_id });
}

async function resumedFormalReadback(peer) {
  peer.identity = await invoke(peer, "identity_auth_status", "identity.auth_status", {});
  assert.equal(peer.identity.phase, "authenticated", "Resume requires normal restored authentication; no registration or bypass");
  const dialogue = JSON.parse(await readFile(resolve(process.env.YICHEN_TEST_RESUME_ROOT, "server-model-dialogue.json"), "utf8"));
  const runId = process.env.YICHEN_TEST_FORMAL_RUN_ID;
  assert.match(runId ?? "", /^xrun_[a-f0-9]{32}$/);
  const endpoint = JSON.parse(await readFile(resolve(peer.directory, "system/agent-bridge/endpoint.json"), "utf8"));
  assert.equal(endpoint.pid, peer.child.pid, "Use the newly started native diagnostic bridge, not a stale endpoint");
  const nativeRead = async (path) => {
    const response = await fetch(`http://127.0.0.1:${endpoint.port}${path}`, {
      headers: { Authorization: `Bearer ${endpoint.token}` }, signal: AbortSignal.timeout(180_000),
    });
    const result = await response.json();
    assert.ok(response.ok && result.ok, `Native diagnostic read failed: ${result.error?.code ?? response.status}`);
    return result.data;
  };
  const formal = await nativeRead(`/api/agent/v1/xingshi/formal/run?run_id=${runId}`);
  const integrity = await nativeRead(`/api/agent/v1/xingshi/formal/integrity?run_id=${runId}`);
  const details = await relationshipDetails(peer);
  const record = details.find((item) => item.channel_identities?.yichen?.account_ids.some((account) =>
    account.account_id === dialogue.member_id && account.ingress_domain === "external_channel"
      && account.stable_endpoint === `yichen_framework:${dialogue.workspace}`));
  await writeFile(resolve(root, "resumed-formal-readback.json"), `${JSON.stringify({
    source_root: resolve(process.env.YICHEN_TEST_RESUME_ROOT), scope: "Existing isolated synthetic model task; no model request or business mutation",
    formal, integrity, record: record ?? null,
  }, null, 2)}\n`);
  assert.ok(["completed", "completed_noop"].includes(formal.run.status), "Authoritative host run must have committed");
  assert.equal(formal.job?.state, "succeeded");
  assert.equal(integrity.read_only, true);
  assert.equal(integrity.run_id, runId);
  assert.ok(integrity.commit_receipts.length > 0, "Retain actual host commit receipts, not only the sidecar finish ACK");
  assert.ok(record, "Exact original channel account/endpoint must be present");
  assert.ok(record.person_id.startsWith("PID_"));
  assert.notEqual(record.person_id, dialogue.member_id);
  assert.notEqual(record.person_id, peer.identity.person_id);
  assert.ok(Object.values(record.objective_identity_attributes).includes(dialogue.name));
  assert.ok(Object.values(record.objective_identity_attributes).includes("软件测试员"));
  for (const alias of ["小乙", "远帆"]) {
    assert.ok(Object.values(record.objective_identity_attributes).some((value) => value.includes(alias)), `Source-supported ${alias} missing`);
  }
  assert.ok(!JSON.stringify(record.objective_identity_attributes).includes(dialogue.member_id));
  assert.ok(!JSON.stringify(record.objective_identity_attributes).includes("Member B"));
  const account = record.channel_identities.yichen.account_ids.find((item) => item.account_id === dialogue.member_id);
  assert.equal(record.channel_identity_index[account.account_key], dialogue.member_id);
}

try {
  const a = await check("start-packaged-a", () => startPeer("A", "127.0.0.2"));
  if (process.env.YICHEN_TEST_SCENARIO === "formal-readback") {
    await check("r6-existing-real-model-formal-host-commit-and-custom-identity-readback", () => resumedFormalReadback(a));
    report.status = "passed";
  } else {
  await check("formal-authentication-a", () => configure(a));
  if (process.env.YICHEN_TEST_SCENARIO === "finance") {
    await check("packaged-manual-browser-financial-create-and-navigate-denial", () => financialNavigationDenial(a));
    report.status = "passed";
  } else {
  const b = await check("start-packaged-b", () => startPeer("B", "127.0.0.3"));
  await check("formal-authentication-b", () => configure(b));
  for (const peer of peers) peer.initialMetrics = await processMetrics(peer);
  assert.notEqual(a.identity.person_id, b.identity.person_id);
  assert.notEqual(a.identity.personal_workspace_id, b.identity.personal_workspace_id);
  if (!positionOnly) {
    await attempt("personal-a-host-b-client", () => personalLink(a, b));
    await attempt("personal-b-host-a-client", () => personalLink(b, a));
  }
  const serverA = await attempt("server-a-host-b-client-identity-and-pixel-room", () => serverLink(a, b));
  assert.ok(serverA, "Required visitor authentication failed; stop instead of continuing unknown-outcome operations");
  if (performanceOnly && !relayOnly && !pixelOnly) {
    await attempt("trusted-personal-source-shared-groups-send-and-dynamic-room",()=>trustedSharedProjection(a,b));
  }
  if (!positionOnly) {
  const serverB = await attempt("server-b-host-a-client-identity-and-pixel-room", () => serverLink(b, a));
  assert.ok(serverB, "Required reverse visitor authentication failed; stop before model acceptance");
  if (b.serverTest) await attempt("a-host-b-client-group-members-and-local-management", () => serverGroupDialogue(a, b));
  if (a.serverTest) await attempt("b-host-a-client-group-members-and-local-management", () => serverGroupDialogue(b, a));
  if (b.serverTest) await attempt("a-original-published-room-equals-b-server-projection", () => sameOwnerRoomSource(a, b));
  if (a.serverTest) await attempt("b-original-published-room-equals-a-server-projection", () => sameOwnerRoomSource(b, a));
  }
  const appearanceOnly = positionOnly || process.env.YICHEN_TEST_SCENARIO === "appearance-only";
  const repairFollowup = appearanceOnly || process.env.YICHEN_TEST_SCENARIO === "repair-followup";
  if (repairFollowup) {
    if (b.serverTest) await attempt("b-visiting-a-narrow-pixel-room-render", () => nativePixelRoom(b, b.serverTest.workspace, "server"));
    await attempt("a-personal-pixel-room-for-model-view-lifecycle", () => nativePixelRoom(a));
    if (b.serverTest) await attempt("a-native-and-b-visitor-same-room-actors-and-positions", () => sameOwnerRoomActors(a, b));
    await attempt("a-original-viewer-sprite-is-in-frame", () => viewerActorIsFramed(a, "owner"));
    if (b.serverTest) await attempt("b-visitor-viewer-sprite-is-in-frame", () => viewerActorIsFramed(b, `member:${b.serverTest.member.member_id}`));
    if (!positionOnly && b.serverTest) await attempt("b-selected-ai-appearance-published-and-persistently-cached", () => pixelAiAppearanceRoundtrip(a, b));
    if (performanceOnly) {
      if (!pixelOnly) await attempt("guest-local-model-relay-and-closed-view-continuation",()=>guestModelRelay(a,b));
      if (!relayOnly) {
      await nativePixelRoom(a);
      await nativePixelRoom(b,b.serverTest.workspace,"server");
      await attempt("guest-selected-ai-appearance-and-cache",()=>pixelAiAppearanceRoundtrip(a,b));
      await attempt("pixel-performance-consolidated",()=>pixelPerformance(a,b));
      }
    } else if (appearanceOnly && b.serverTest) {
      if (animationAudit && process.env.YICHEN_TEST_SCENARIO !== "animation-frames-only")
        await attempt("animation-audit-cache-fixture-restoration", () => pixelAiAppearanceRoundtrip(a, b));
      await attempt("own-beichen-fixed-tile-seat-and-reopened-view-projection", () => beichenFixedPositions(a, b));
      if (process.env.YICHEN_TEST_SCENARIO === "animation-audit") await attempt("pixel-performance-complete-action-pack", () => pixelPerformance(a, b));
    }
    if (!positionOnly && b.serverTest) await attempt("same-owner-new-appearance-connected-room-idle-resource-sample", visibleSharedRoomIdleSample);
    const configured = !appearanceOnly && await attempt("A-configure-authorized-volcengine", async () => { await configureVolcengine(a); return true; });
    if (configured && process.env.YICHEN_TEST_REUSE_BROWSER_EVIDENCE) {
      await attempt("r5-real-browser-receipts-reused-with-correct-dom-language-oracle", reuseBrowserRead);
    } else if (configured) await attempt("a-real-model-browser-read-without-confirmation", () => realModelBrowserRead(a));
    if (configured && b.serverTest) {
      const dialogue = await attempt("b-to-a-real-server-model-dialogue-for-identity-repair", () => serverModelDialogue(a, b));
      if (dialogue) await attempt("a-model-organizer-and-custom-field-channel-identity-readback", () => modelRelationshipWrite(a, b));
    }
  } else {
  if (a.serverTest) await attempt("a-interconnected-server-pixel-room-render", () => nativePixelRoom(a, a.serverTest.workspace, "server"));
  if (b.serverTest) await attempt("b-interconnected-server-pixel-room-render", () => nativePixelRoom(b, b.serverTest.workspace, "server"));
  await attempt("a-personal-pixel-room-after-hosting", () => nativePixelRoom(a));
  const sameRoom = b.serverTest && await attempt("a-native-and-b-visitor-same-room-actors-and-positions", () => sameOwnerRoomActors(a, b));
  if (sameRoom) await attempt("same-owner-connected-room-idle-resource-sample", visibleSharedRoomIdleSample);
  await attempt("b-personal-pixel-room-after-hosting", () => nativePixelRoom(b));
  if (process.env.YICHEN_TEST_VOLC_CHANNEL_CONFIG && process.env.YICHEN_TEST_SCENARIO !== "interconnect") {
    for (const peer of peers) {
      const configured = await attempt(`${peer.label}-configure-authorized-volcengine`, async () => { await configureVolcengine(peer); return true; });
      if (configured) await attempt(`${peer.label}-real-native-model-reply-and-pixel-bubble`, () => nativeReplyAndBubble(peer));
    }
    if (a.frontend) await attempt("a-real-model-browser-read-without-confirmation", () => realModelBrowserRead(a));
    if (b.serverTest) {
      const dialogue = await attempt("b-to-a-real-server-model-dialogue", () => serverModelDialogue(a, b));
      if (dialogue) await attempt("a-model-organizer-and-channel-identity-readback", () => modelRelationshipWrite(a, b));
    }
  }
  }
  for (const peer of peers) {
    const finalMetrics = await processMetrics(peer);
    report.checks.push({ name: `${peer.label}-main-process-resource-sample`, status: "measured",
      scope: "Main desktop process only; excludes WebView2, sidecars and PostgreSQL",
      elapsed_ms: finalMetrics.observed_at_ms - peer.initialMetrics.observed_at_ms,
      cpu_seconds: finalMetrics.CPU - peer.initialMetrics.CPU,
      working_set_bytes: finalMetrics.WorkingSet64, private_memory_bytes: finalMetrics.PrivateMemorySize64 });
    report.checks.push({ name: `${peer.label}-owned-process-tree-resource-sample`, status: "measured",
      scope: "Owned desktop descendant processes; summed working sets include shared pages, not unique physical RAM",
      process_count: finalMetrics.tree.length,
      summed_working_set_bytes: finalMetrics.tree.reduce((sum, item) => sum + item.WorkingSet64, 0),
      summed_private_bytes: finalMetrics.tree.reduce((sum, item) => sum + item.PrivateMemorySize64, 0),
      processes: finalMetrics.tree });
    await peer.page.screenshot({ path: resolve(peer.directory, "final-screen.png") });
    report.checks.push({ name: `${peer.label}-frontend-errors`, status: peer.pageErrors.length ? "failed" : "passed", count: peer.pageErrors.length });
  }
  if (!positionOnly && b.serverTest) await attempt("b-closed-projection-views-preserve-a-server-connection", () => closedViewKeepalive(a, b));
  if (!repairFollowup && a.serverTest) await attempt("a-closed-projection-views-preserve-b-server-connection", () => closedViewKeepalive(b, a));
  report.status = report.checks.some((item) => item.status === "failed") ? "failed"
    : report.checks.some((item) => item.status === "requires_decision") ? "contracts_passed_with_mechanism_gaps" : "passed";
  if (report.status === "failed") process.exitCode = 1;
  }
  }
} catch (error) {
  report.status = "failed";
  console.error(String(error.message));
  process.exitCode = 1;
} finally {
  for (const peer of peers) {
    if (peer.directory !== resolve(root, peer.label)) {
      (report.test_credential_cleanup_exclusions ??= []).push({ peer: peer.label, reason: "retained_resume_source" });
    } else if (!report.test_credential_manifest?.entries.some((entry) => entry.peer === peer.label)) {
      try { await captureTestGovernanceCredential(peer); }
      catch (error) {
        (report.test_credential_capture_gaps ??= []).push({ peer: peer.label, error: String(error.message).slice(0, 300) });
        report.status = "failed";
        process.exitCode = 1;
      }
    }
    if (peer.page) {
      try {
        const plan = await invoke(peer, "desktop_exit_plan", "desktop.exit_plan", {}, 5000);
        await invoke(peer, "desktop_exit_confirm", "desktop.exit_confirm", { confirmation: plan.confirmation }, 5000);
      } catch { /* Owned process tree is the final cleanup fallback. */ }
    }
    const deadline = performance.now() + 20_000;
    while (peer.child.exitCode === null && performance.now() < deadline) await delay(200);
    if (peer.child.exitCode === null) {
      await new Promise((done) => spawn("taskkill", ["/PID", String(peer.child.pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" }).once("exit", done));
    }
    if (peer.browser) await peer.browser.close().catch(() => {});
  }
  const reportName = "report.json";
  await writeFile(resolve(root, reportName), `${JSON.stringify(report, null, 2)}\n`);
  try {
    const { stdout } = await runFile("pwsh", ["-NoProfile", "-File", resolve("tools/verify/cleanup-isolated-test-credentials.ps1"), "-RunRoot", root, "-Apply"],
      { windowsHide: true, timeout: 30_000 });
    report.test_credential_cleanup = JSON.parse(stdout.trim());
  } catch (error) {
    report.test_credential_cleanup = { status: "failed", error: String(error.message).slice(0, 300) };
    report.status = "failed";
    process.exitCode = 1;
  }
  await writeFile(resolve(root, reportName), `${JSON.stringify(report, null, 2)}\n`);
  console.log(`Report: ${resolve(root, reportName)}`);
  process.exit(process.exitCode ?? 0);
}
