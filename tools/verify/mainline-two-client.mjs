import { createHash, randomBytes } from "node:crypto";
import { appendFileSync, constants, createReadStream } from "node:fs";
import { copyFile, lstat, mkdir, readFile, readdir, realpath, writeFile } from "node:fs/promises";
import { basename, dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { connect as connectTls } from "node:tls";
import * as native from "./native-session.mjs";
import { runServerCommunicationCases, WINWIN_CASE_SCOPE } from "./winwin-communication-cases.mjs";

export const SCOPE = WINWIN_CASE_SCOPE;
const HEX = /^[a-f0-9]{64}$/u;
const LABELS = ["host", "guest"];
const ADDRESSES = ["127.0.0.2", "127.0.0.3"];
const RUNTIME_ENTRIES = { beichen: "beichen-sidecar.exe", postgres: "bin/postgres.exe", workbench: "llm-workbench-sidecar.exe" };
const RESOURCE_ROOTS = new Set(["assets", "tool_packages", "runtime/ocr-runtime", "runtime/model-assets", "runtime/file-worker", "runtime/beichen-sidecar"]);
const RESOURCE_FILES = new Set(["runtime/ocr-runtime-manifest.json", "yichen-model-assets-manifest.json"]);
export const RESOURCE_COPY_LIMITS = Object.freeze({ files: 250_000, bytes: 10 * 1024 ** 3 });
const FIXTURES = { image: "image.png", animation: "animation.gif", sticker: "sticker.png", file: "material.bin" };
const nonce = () => randomBytes(16).toString("hex");
const error = (code, unknown = false) => Object.assign(new Error(`mainline_two_client.${code}`), { unknown });
const need = (condition, code) => { if (!condition) throw error(code); };
const record = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const exactKeys = (value, keys) => record(value) && Object.keys(value).sort().join(",") === [...keys].sort().join(",");
const contained = (root, path) => {
  const part = relative(resolve(root), resolve(path));
  return !!part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`);
};
const samePath = (left, right) => native.pathKey(left) === native.pathKey(right);

export function parseArguments(args) {
  const values = new Map();
  for (let index = 0; index < args.length; index++) {
    const key = args[index];
    need(["--execute-two-client", "--plan", "--workspace", "--fixture-root"].includes(key), "unknown_argument");
    need(!values.has(key), "duplicate_argument");
    if (key === "--execute-two-client") values.set(key, true);
    else {
      const value = args[++index];
      need(typeof value === "string" && !value.startsWith("--"), "argument_value_required");
      values.set(key, value);
    }
  }
  need(values.get("--execute-two-client") === true && values.has("--plan") && values.has("--workspace"), "explicit_execution_and_plan_required");
  const workspace = resolve(values.get("--workspace"));
  const fixtureRoot = resolve(workspace, values.get("--fixture-root") ?? `.validation/mainline-two-client-${nonce()}`);
  need(contained(resolve(workspace, ".validation"), fixtureRoot), "fixture_outside_validation");
  return { workspace, fixtureRoot, planPath: resolve(workspace, values.get("--plan")) };
}

export function validatePlan(plan) {
  need(exactKeys(plan, ["schema_version", "executable", "playwright_package", "runtime_roots", "resources", "fixtures"])
    && plan.schema_version === 1, "plan_shape_invalid");
  const input = (value) => exactKeys(value, ["path", "sha256"]) && typeof value.path === "string" && isAbsolute(value.path) && HEX.test(value.sha256);
  need(input(plan.executable) && /^(yichen|yichen-desktop)\.exe$/iu.test(basename(plan.executable.path)), "explicit_executable_seal_required");
  need(typeof plan.playwright_package === "string" && isAbsolute(plan.playwright_package), "explicit_playwright_required");
  need(exactKeys(plan.runtime_roots, Object.keys(RUNTIME_ENTRIES)) && Object.values(plan.runtime_roots).every(input), "explicit_runtime_seals_required");
  need(exactKeys(plan.fixtures, Object.keys(FIXTURES)) && Object.values(plan.fixtures).every(input), "explicit_synthetic_fixtures_required");
  need(Array.isArray(plan.resources) && plan.resources.length <= 8, "resource_scope_invalid");
  const targets = new Set();
  for (const entry of plan.resources) {
    need(exactKeys(entry, ["source", "destination"]) && typeof entry.source === "string" && isAbsolute(entry.source)
      && (RESOURCE_ROOTS.has(entry.destination) || RESOURCE_FILES.has(entry.destination)) && !targets.has(entry.destination), "resource_scope_invalid");
    if (entry.destination === "runtime/beichen-sidecar") need(samePath(entry.source, plan.runtime_roots.beichen.path), "beichen_resource_source_mismatch");
    targets.add(entry.destination);
  }
  return plan;
}

export async function ordinaryPath(path, kind) {
  const absolute = resolve(path);
  const info = await lstat(absolute);
  need(!info.isSymbolicLink() && (kind === "directory" ? info.isDirectory() : info.isFile()), "ordinary_source_required");
  need(samePath(await realpath(absolute), absolute), "redirected_source_refused");
  let parent = dirname(absolute);
  while (parent !== dirname(parent)) {
    const item = await lstat(parent);
    need(item.isDirectory() && !item.isSymbolicLink() && samePath(await realpath(parent), parent), "redirected_ancestor_refused");
    parent = dirname(parent);
  }
  return info;
}

export async function hashFile(path) {
  const hash = createHash("sha256");
  for await (const bytes of createReadStream(path)) hash.update(bytes);
  return hash.digest("hex");
}

async function sealedInput(input, path = input.path, limit = 4 * 1024 ** 3) {
  const info = await ordinaryPath(path, "file");
  need(info.size > 0 && info.size <= limit && await hashFile(path) === input.sha256, "source_seal_mismatch");
  return { path, byte_length: info.size, sha256: input.sha256 };
}

export async function readPlan(path) {
  need((await ordinaryPath(path, "file")).size <= 2 * 1024 * 1024, "plan_size_invalid");
  return validatePlan(JSON.parse(await readFile(path, "utf8")));
}

export function admitResourceCopy(budget, size) {
  need(++budget.files <= RESOURCE_COPY_LIMITS.files && (budget.bytes += size) <= RESOURCE_COPY_LIMITS.bytes, "resource_budget_exceeded");
}

async function copyResource(source, target, inventory, budget) {
  const info = await lstat(source);
  need(!info.isSymbolicLink() && samePath(await realpath(source), resolve(source)), "resource_alias_refused");
  if (info.isDirectory()) {
    await mkdir(target);
    for (const name of (await readdir(source)).sort()) await copyResource(resolve(source, name), resolve(target, name), inventory, budget);
  } else {
    need(info.isFile(), "resource_budget_exceeded");
    admitResourceCopy(budget, info.size);
    const digest = await hashFile(source);
    await copyFile(source, target, constants.COPYFILE_EXCL);
    need(await hashFile(target) === digest, "copied_resource_changed");
    inventory.push({ source, target, byte_length: info.size, sha256: digest });
  }
}

export async function createFreshFixture(options, plan) {
  validatePlan(plan);
  const validation = resolve(options.workspace, ".validation");
  await ordinaryPath(validation, "directory");
  need(contained(validation, options.fixtureRoot), "fixture_outside_validation");
  await ordinaryPath(dirname(options.fixtureRoot), "directory");
  const inputs = { executable: await sealedInput(plan.executable), runtimes: {}, fixtures: {} };
  await ordinaryPath(plan.playwright_package, "file");
  for (const [key, file] of Object.entries(RUNTIME_ENTRIES)) {
    await ordinaryPath(plan.runtime_roots[key].path, "directory");
    inputs.runtimes[key] = await sealedInput(plan.runtime_roots[key], resolve(plan.runtime_roots[key].path, file));
  }
  for (const [key, value] of Object.entries(plan.fixtures)) {
    need([resolve(options.workspace, "tests/fixtures"), validation].some((root) => contained(root, value.path)), "fixture_source_outside_synthetic_roots");
    inputs.fixtures[key] = await sealedInput(value, value.path, 32 * 1024 * 1024);
  }
  for (const resource of plan.resources) {
    need(!samePath(resource.source, options.fixtureRoot) && !contained(resource.source, options.fixtureRoot)
      && !contained(options.fixtureRoot, resource.source), "resource_fixture_overlap");
    await ordinaryPath(resource.source, RESOURCE_ROOTS.has(resource.destination) ? "directory" : "file");
  }
  // Exclusive creation is the no-adoption boundary. No resume or cleanup path exists.
  await mkdir(options.fixtureRoot);
  const paths = { root: options.fixtureRoot, workspace: options.workspace, peers: [], inputs, copied_resources: [] };
  await mkdir(resolve(paths.root, "dialogs"));
  await writeFile(resolve(paths.root, "events.jsonl"), "", { flag: "wx" });
  await writeFile(resolve(paths.root, "commands.jsonl"), "", { flag: "wx" });
  for (const [index, label] of LABELS.entries()) {
    const directory = resolve(paths.root, label);
    const peer = { label, address: ADDRESSES[index], directory, installation: resolve(directory, "installation"),
      dataRoot: resolve(directory, "data"), profile: resolve(directory, "webview"), temp: resolve(directory, "temp"), downloads: resolve(directory, "downloads"), fixtureFiles: {} };
    await mkdir(directory);
    for (const path of [peer.installation, peer.dataRoot, peer.profile, peer.temp, peer.downloads, resolve(directory, "media")]) await mkdir(path);
    peer.executable = resolve(peer.installation, "yichen.exe");
    await copyFile(plan.executable.path, peer.executable, constants.COPYFILE_EXCL);
    need(await hashFile(peer.executable) === plan.executable.sha256, "copied_executable_changed");
    const budget = { files: 0, bytes: 0 };
    for (const resource of plan.resources) {
      const target = resolve(peer.installation, resource.destination);
      await mkdir(dirname(target), { recursive: true });
      await copyResource(resource.source, target, paths.copied_resources, budget);
      if (resource.destination === "runtime/beichen-sidecar") need(await hashFile(resolve(target, RUNTIME_ENTRIES.beichen))
        === plan.runtime_roots.beichen.sha256, "copied_beichen_runtime_changed");
    }
    for (const [key, name] of Object.entries(FIXTURES)) {
      const path = resolve(directory, "media", name);
      await copyFile(plan.fixtures[key].path, path, constants.COPYFILE_EXCL);
      need(await hashFile(path) === plan.fixtures[key].sha256, "copied_fixture_changed");
      peer.fixtureFiles[key] = path;
    }
    need((await readdir(peer.dataRoot)).length === 0, "data_must_start_empty");
    paths.peers.push(peer);
  }
  return paths;
}

export function childEnvironment(plan, peer, port, parent = process.env) {
  const env = native.nativeEnvironment(peer.dataRoot, peer.profile, port);
  for (const key of Object.keys(env)) delete env[key];
  for (const key of ["SystemRoot", "WINDIR", "PATH", "PATHEXT", "COMSPEC", "TEMP", "TMP", "LOCALAPPDATA", "APPDATA", "USERPROFILE", "PROGRAMDATA", "HOMEDRIVE", "HOMEPATH", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE"]) {
    const found = Object.keys(parent).find((name) => name.toLowerCase() === key.toLowerCase());
    if (found) env[found] = parent[found];
  }
  return { ...env, TEMP: peer.temp, TMP: peer.temp, YICHEN_DATA_ROOT: peer.dataRoot, WEBVIEW2_USER_DATA_FOLDER: peer.profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1`,
    YICHEN_BEICHEN_RUNTIME_ROOT: plan.runtime_roots.beichen.path, YICHEN_POSTGRES_RUNTIME_ROOT: plan.runtime_roots.postgres.path,
    YICHEN_LLM_WORKBENCH_RUNTIME_ROOT: plan.runtime_roots.workbench.path };
}

export function attachCommandJournal(peer, append) {
  const commands = [];
  Object.defineProperty(commands, "push", { value(row) {
    // Native-session pushes this row before evaluating the one original IPC.
    append({ kind: "native_submission", peer: peer.label, ...row });
    return Array.prototype.push.call(this, row);
  } });
  peer.record.commands = commands;
}

export function hasUnknown(report, exceptDialog = null) {
  return report.peers.some((peer) => peer.commands?.some((row) => row.outcome === "unknown"
    && !(row.command === "desktop.exit_confirm" && peer.natural_exit?.code === 0 && peer.natural_exit?.signal === null && peer.output_completion?.complete === true)))
    || report.dialogs.some((step) => step !== exceptDialog && !["completed", "cancelled", "rejected"].includes(step.outcome));
}

export async function waitForCuaReceipt(path, ticket, { timeoutMs = 180_000, pause = native.delay, now = Date.now } = {}) {
  const deadline = now() + timeoutMs;
  while (now() < deadline) {
    try {
      const info = await ordinaryPath(path, "file");
      need(info.size > 0 && info.size <= 16_384, "cua_receipt_invalid");
      const value = JSON.parse(await readFile(path, "utf8"));
      need(exactKeys(value, ["schema_version", "nonce", "peer", "operation", "status", "selected_paths"])
        && value.schema_version === 1 && value.nonce === ticket.nonce && value.peer === ticket.peer && value.operation === ticket.operation
        && ["completed", "cancelled"].includes(value.status) && Array.isArray(value.selected_paths)
        && value.selected_paths.every((item) => typeof item === "string" && isAbsolute(item)), "cua_receipt_invalid");
      return value;
    } catch (reason) { if (reason.code !== "ENOENT") throw reason; }
    await pause(250);
  }
  throw error("cua_receipt_unknown_no_replay", true);
}

export async function selectFixtureFiles(context, peer, keys) {
  const expected = keys.map((key) => peer.fixtureFiles[key]);
  const step = await context.dialogTicket(peer, "native_open", expected);
  const options = { directory: false, multiple: expected.length > 1, recursive: false,
    defaultPath: dirname(expected[0]), title: `WINWIN ${peer.label} ${step.nonce}`, filters: [] };
  let timer;
  try {
    const original = peer.page.evaluate(({ options }) => window.__TAURI_INTERNALS__.invoke("plugin:dialog|open", { options }), { options });
    const pending = original.then((value) => {
      step.native_return_observed = true;
      Promise.resolve(context.persist("original_dialog_return_observed")).catch(() => { step.observation_persist_failed = true; });
      return value;
    }, () => {
      step.outcome = "rejected";
      Promise.resolve(context.persist("original_dialog_rejected")).catch(() => { step.observation_persist_failed = true; });
      throw error("native_dialog_rejected");
    });
    const selected = await Promise.race([pending, new Promise((_, reject) => {
      timer = setTimeout(() => reject(error("native_dialog_unknown_no_replay", true)), context.dialogTimeoutMs ?? 180_000);
    })]);
    const receipt = await context.cuaReceipt(step);
    if (selected === null) {
      need(receipt.status === "cancelled" && receipt.selected_paths.length === 0, "cua_native_selection_mismatch");
      step.outcome = "cancelled"; throw error("native_selection_cancelled");
    }
    const paths = Array.isArray(selected) ? selected : [selected];
    need(receipt.status === "completed" && paths.length === expected.length && receipt.selected_paths.length === paths.length
      && new Set(paths.map(native.pathKey)).size === paths.length
      && paths.every((path) => typeof path === "string" && expected.some((item) => samePath(path, item))
        && receipt.selected_paths.some((item) => samePath(path, item))), "cua_native_selection_mismatch");
    for (const path of paths) {
      await ordinaryPath(path, "file");
      const key = keys.find((item) => samePath(peer.fixtureFiles[item], path));
      need(await hashFile(path) === context.plan.fixtures[key].sha256, "selected_fixture_changed");
    }
    step.outcome = "completed";
    await context.persist("native_selection_observed");
    const selectedRefs = await context.call(peer, "system_file_picker_register", "system_file_picker.register", {
      component_scope: null, request: { request_id: step.nonce, mode: "files", multiple: expected.length > 1,
        recursive: false, title: options.title, filters: [], purpose: "validation.winwin_fixture" }, selected_paths: paths,
    });
    need(selectedRefs.request_id === step.nonce && typeof selectedRefs.selection_id === "string"
      && selectedRefs.status === "selected" && selectedRefs.items.length === expected.length
      && selectedRefs.items.every((item) => item.kind === "file" && typeof item.item_ref === "string"), "native_selection_references_missing");
    return selectedRefs.items.map((item) => item.item_ref);
  } finally { clearTimeout(timer); await context.persist("native_selection_finalized"); }
}

export async function prepareCommunicationFixtures(context, peer) {
  const images = await selectFixtureFiles(context, peer, ["image", "animation"]);
  const prepared = await context.call(peer, "beichen_conversation_image_prepare", "beichen.conversation_image_prepare", { item_refs: images });
  need(prepared.version === 1 && prepared.attachments?.length === 2, "native_images_missing");
  const [stickerRef] = await selectFixtureFiles(context, peer, ["sticker"]);
  const sticker = await context.call(peer, "conversation_sticker_import", "conversation.sticker_import", { item_ref: stickerRef, tags: ["winwin-synthetic"] });
  const staged = await context.call(peer, "conversation_sticker_stage", "conversation.sticker_stage", { id: sticker.id });
  need(staged.content_attachment?.metadata?.sticker?.id === sticker.id, "native_sticker_missing");
  const files = await context.call(peer, "beichen_conversation_file_prepare", "beichen.conversation_file_prepare", {
    item_refs: await selectFixtureFiles(context, peer, ["file"]),
  });
  need(files.version === 1 && files.files?.length === 1, "native_file_missing");
  const { composeHumanConversationContent, conversationContentLegacyBody } = await import("../../apps/yichen-desktop-ui/src/platform/conversation-content.ts");
  const content = composeHumanConversationContent(`WINWIN native ${peer.label}`, [...prepared.attachments, staged.content_attachment]);
  return { content, contentLegacyBody: conversationContentLegacyBody(content), files: files.files };
}

export async function saveCommunicationFile(context, { endpoint, workspaceId, conversationId, messageId, file }) {
  need(typeof file.display_name === "string" && basename(file.display_name) === file.display_name
    && /^[a-f0-9]{32}$/u.test(file.file_ref.file_id), "download_name_invalid");
  const path = resolve(endpoint.downloads, `${file.file_ref.file_id}-${file.display_name}`);
  need(contained(endpoint.downloads, path) && !(await native.exists(path)), "download_target_must_be_new");
  const step = await context.dialogTicket(endpoint.peer, "native_save", [path]);
  const reply = await context.call(endpoint.peer, "beichen_conversation_file_download", "beichen.conversation_file_download", {
    workspace_id: workspaceId, scope: "server", conversation_id: conversationId, message_id: messageId,
    reference: { kind: "file", file_ref: file.file_ref },
  }, { activeDialog: step });
  step.native_return_observed = true;
  step.native_status = reply.status;
  await context.persist("original_save_return_observed");
  const receipt = await context.cuaReceipt(step);
  if (reply.status === "cancelled") {
    need(receipt.status === "cancelled" && receipt.selected_paths.length === 0, "cua_native_save_mismatch");
    step.outcome = "cancelled"; throw error("native_save_cancelled");
  }
  need(reply.version === 1 && reply.status === "saved" && reply.file_name === basename(path)
    && reply.byte_length === file.file_ref.byte_length && receipt.status === "completed" && receipt.selected_paths.length === 1
    && samePath(receipt.selected_paths[0], path), "cua_native_save_mismatch");
  const info = await ordinaryPath(path, "file");
  need(info.size === file.file_ref.byte_length && await hashFile(path) === file.file_ref.sha256, "native_download_bytes_mismatch");
  step.outcome = "completed";
  step.native_return_observed = true;
  await context.persist("native_saved_file_observed");
  return { path };
}

export async function configureIdentity(context, peer) {
  const status = await context.call(peer, "identity_auth_status", "identity.auth_status", {});
  need(status.phase === "locked" && status.setup_state === "first_registration_required" && status.identity_count === 0, "fresh_identity_required");
  const credential = `Synthetic-${nonce()}`;
  await writeFile(resolve(peer.directory, "synthetic-identity-private.json"), JSON.stringify({ schema_version: 1, passphrase: credential }) + "\n", { flag: "wx" });
  await context.call(peer, "identity_create", "identity.create", {
    account_name: `mainline-${peer.label}`, display_name: `WINWIN ${peer.label}`, device_name: `Synthetic ${peer.label}`, passphrase: credential,
  });
  const confirmed = await context.call(peer, "identity_confirm_backup", "identity.confirm_backup", {});
  peer.identity = confirmed.status;
  need(peer.identity.phase === "authenticated" && peer.identity.session_kind === "formal_device"
    && HEX.test(peer.identity.person_id) && /^[a-f0-9]{32}$/u.test(peer.identity.personal_workspace_id), "normal_authentication_required");
  peer.record.identity = { person_id: peer.identity.person_id, personal_workspace_id: peer.identity.personal_workspace_id, session_kind: peer.identity.session_kind };
  const mode = await context.call(peer, "runtime_mode_status", "runtime.mode_status", {});
  await context.call(peer, "runtime_mode_change", "runtime.mode_change", { mode: "hybrid", expected_revision: mode.revision });
  const network = await context.call(peer, "interconnect_network_settings_status", "interconnect.network_settings.status", {});
  peer.personalPort = await context.port();
  peer.serverPort = await context.port();
  peer.endpoint = `https://${peer.address}:${peer.serverPort}`;
  await context.call(peer, "interconnect_network_settings_update", "interconnect.network_settings.update", {
    expected_revision: network.revision, personal_device_port: peer.personalPort, circle_server_port: peer.serverPort,
  });
}

export async function assertNoEnabledModelRoutes(context, peer) {
  const embed = await context.call(peer, "beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false });
  const url = new URL(embed.url);
  need(url.protocol === "http:" && url.hostname === "127.0.0.1" && !url.username && !url.password, "frontend_not_loopback");
  const token = new URLSearchParams(url.hash.slice(1)).get("access_token");
  need(token, "normal_frontend_grant_missing");
  const channels = await fetch(new URL("/api/llm/channels", url.origin), {
    headers: { "X-Yichen-Embed-Token": token }, signal: AbortSignal.timeout(30_000),
  });
  need(channels.ok, "model_route_read_unavailable");
  const catalog = await channels.json();
  need(Array.isArray(catalog.channels) && catalog.channels.every((channel) => channel.enabled === false), "enabled_model_route_refused");
  peer.record.model_routes = { enabled: 0, provider_calls_dispatched_by_runner: 0, model_configuration_modified: false };
}

async function readUntil(context, read, predicate, code, timeoutMs = 90_000) {
  const deadline = Date.now() + timeoutMs;
  do {
    const value = await read();
    if (predicate(value)) return value;
    await context.pause(1000);
  } while (Date.now() < deadline);
  throw error(code);
}

export async function probeTls(endpoint, expectedFingerprint) {
  const url = new URL(endpoint);
  need(ADDRESSES.includes(url.hostname) && url.protocol === "https:" && HEX.test(expectedFingerprint), "tls_fixture_invalid");
  return new Promise((done, reject) => {
    // Read-only self-signed certificate observation, never a product trust override.
    const socket = connectTls({ host: url.hostname, port: Number(url.port), rejectUnauthorized: false });
    socket.setTimeout(10_000, () => socket.destroy(error("tls_observation_unknown", true)));
    socket.once("error", reject);
    socket.once("secureConnect", () => {
      const actual = socket.getPeerCertificate().fingerprint256?.replaceAll(":", "").toLowerCase();
      socket.end();
      if (actual !== expectedFingerprint) reject(error("tls_fingerprint_mismatch"));
      else done({ address: url.hostname, fingerprint_sha256: actual });
    });
  });
}

export async function initializeServer(context, peer) {
  await readUntil(context, () => context.call(peer, "server_initialization_readiness", "server.initialization_readiness", {}),
    (value) => value.can_initialize === true, "initialization_readiness_unknown");
  const initialized = await context.call(peer, "server_initialization_start", "server.initialization_start", {
    display_name: `WINWIN ${peer.label}`, candidate_addresses: [peer.endpoint], requested_at_unix_ms: Date.now(), license_expires_at_unix_ms: null,
  });
  need(initialized.workspace_id && initialized.workspace_id !== peer.identity.personal_workspace_id, "server_workspace_missing");
  await context.call(peer, "server_control_set_listener_enabled", "server.control.listener_enabled_set", { enabled: true });
  const control = await readUntil(context, () => context.call(peer, "server_control_snapshot", "server.control.snapshot", {}),
    (value) => value.initialized && value.listener.enabled && value.listener.tls_fingerprint, "tls_listener_readiness_unknown");
  need(control.workspace_id === initialized.workspace_id && control.invitation_code, "server_invitation_missing");
  peer.serverWorkspaceId = initialized.workspace_id;
  peer.control = control;
  peer.record.endpoint = peer.endpoint;
  peer.record.tls = await context.probeTls(peer.endpoint, control.listener.tls_fingerprint);
}

export async function joinApprovedServer(context, host, guest) {
  let control = host.control;
  const role = control.roles.find((value) => value.kind === "member");
  need(role && control.content.some((item) => item.content_id === "server.conversation" && item.enabled), "normal_member_policy_missing");
  const pixel = control.content.find((item) => item.content_id === "server.pixel_room");
  need(pixel, "pixel_export_missing");
  await context.call(host, "server_control_set_content_availability", "server.control.content_availability_set", {
    content_id: pixel.content_id, enabled: true, expected_policy_generation: control.policy_generation,
    allowed_role_ids: [...new Set([...pixel.allowed_role_ids, role.role_id])].sort(),
  });
  control = await context.call(host, "server_control_snapshot", "server.control.snapshot", {});
  const prepared = await context.call(guest, "workspace_interconnect_prepare_server_join", "workspace.interconnect.server_join_prepare", { invitation_code: control.invitation_code });
  need(prepared.workspace_id === host.serverWorkspaceId && prepared.server_id === control.server_id
    && prepared.registration_policy && !prepared.registration_policy.password_required, "join_preparation_mismatch");
  const nickname = "WINWIN guest member";
  await writeFile(resolve(guest.directory, "synthetic-server-account-private.json"), JSON.stringify({ schema_version: 1,
    account_name: "mainline-guest", password: context.serverPassword }) + "\n", { flag: "wx" });
  await context.call(guest, "workspace_server_account_register", "workspace.server_account.register", {
    join: { target: "server", invitation_code: control.invitation_code, server_nickname: nickname,
      registration_policy_revision: prepared.registration_policy.revision,
      registration_answers: prepared.registration_policy.fields.filter((field) => field.required)
        .map((field) => ({ field_id: field.field_id, value: field.field_id === "user_nickname" ? nickname : "Synthetic acceptance" }))
        .sort((a, b) => a.field_id.localeCompare(b.field_id)) },
    account: { account_name: "mainline-guest", password: context.serverPassword },
  });
  const reviewed = await readUntil(context, () => context.call(host, "server_control_snapshot", "server.control.snapshot", {}),
    (value) => value.pending_applications.some((item) => item.status === "pending_review" && item.display_name === nickname), "application_visibility_unknown");
  const applications = reviewed.pending_applications.filter((item) => item.status === "pending_review" && item.display_name === nickname);
  need(applications.length === 1, "ambiguous_application");
  await context.call(host, "server_control_review_application", "server.control.application_review", {
    application_id: applications[0].application_id, approve: true, primary_role_id: role.role_id,
  });
  const workspace = host.serverWorkspaceId;
  await context.call(guest, "workspace_activate", "workspace.activate", { workspace_id: workspace });
  const directory = await context.call(guest, "workspace_remote_capability_invoke", "workspace.remote_capability.invoke", {
    workspace_id: workspace, content_id: "server.conversation", action: "conversation.directory", effect: "read_only",
    arguments: { after_member_id: null, limit: 100 },
  });
  const guestMember = directory.data.directory.members.filter((item) => item.is_self);
  need(guestMember.length === 1, "guest_member_missing");
  const local = await context.call(host, "server_local_capability_invoke", "server.local_capability.invoke", {
    workspace_id: workspace, content_id: "server.conversation", action: "conversation.directory", effect: "read_only",
    arguments: { after_member_id: null, limit: 100 },
  });
  const hostMember = local.data.directory.members.filter((item) => item.is_self);
  need(hostMember.length === 1 && hostMember[0].member_id !== guestMember[0].member_id, "host_member_missing");
  return { workspaceId: workspace, hostMemberId: hostMember[0].member_id, guestMemberId: guestMember[0].member_id,
    approved_application_id: applications[0].application_id };
}

export async function settleOwnedPeers(report, peers, ports) {
  if (hasUnknown(report) || report.status === "HOLD") {
    report.status = "HOLD";
    report.retained_reason = "Original submission or native dialog is Unknown; preserve Apps, original handles, identities and all temporary responsibility.";
    await ports.persist("unknown_preserved_without_exit_or_replay");
    return;
  }
  for (const peer of [...peers].reverse()) {
    if (!peer.owned) continue;
    try {
      if (!peer.session) {
        report.status = "HOLD";
        peer.record.exit_observation = "native_page_unavailable_no_authority_to_force_exit";
        break;
      }
      need(!peer.exitAttempted, "normal_exit_not_replayed");
      peer.exitAttempted = true;
      await ports.normalExit(peer.session, peer.directory, "normal-exit");
      const completion = await ports.waitForOwnedCompletion(peer.owned, { timeoutMs: 30_000 });
      peer.record.output_completion = completion;
      if (!completion.complete || completion.child_exit?.code !== 0 || completion.child_exit?.signal !== null) {
        report.status = "HOLD";
        peer.record.exit_observation = "completion_unknown_or_failed";
        break;
      }
      if (hasUnknown(report)) {
        report.status = "HOLD";
        peer.record.exit_observation = "original_command_outcome_remains_unknown";
        break;
      }
      if (report.cases?.status === "passed") {
        const cold = await ports.observeScopedCold({ installation: peer.installation, data: peer.dataRoot, oldWebview: peer.profile });
        peer.record.cold = cold;
        if (!cold.inventory_complete || !cold.scope_classification_complete || cold.processes.length !== 0
          || cold.unresolved_relevant_processes.length !== 0 || cold.writer_lock?.exclusive_read_open !== true || cold.postmaster_pid_exists !== false) {
          report.status = "HOLD";
          peer.record.exit_observation = "scoped_cold_not_proven";
          break;
        }
      }
      peer.record.exit_observation = "normal_exit_and_owned_output_observed";
      await ports.persist("normal_exit_observed");
    } catch {
      report.status = "HOLD";
      peer.record.exit_observation = "normal_exit_or_observation_unknown_no_replay";
      break;
    }
  }
  if (report.status !== "HOLD" && report.cases?.status === "passed"
    && peers.length === 2 && peers.every((peer) => peer.record.exit_observation === "normal_exit_and_owned_output_observed")) report.status = "passed";
  await ports.persist("owned_lifecycle_finalized");
}

export async function runMainlineTwoClient(options) {
  need(process.platform === "win32", "windows_required");
  const plan = await readPlan(options.planPath);
  const paths = await createFreshFixture(options, plan);
  const report = { kind: "mainline_two_client", schema_version: 1, status: "running", scope: SCOPE,
    root: paths.root, plan_path: options.planPath, input_inventory: "inputs.json", peers: [], dialogs: [],
    network_boundary: { advertised_test_routes: ADDRESSES, production_listen_address: "0.0.0.0",
      listener_reconfigured_by_runner: false, firewall_reconfigured_by_runner: false },
    restrictions: { force_termination: false, business_retries: 0, auth_bypass: false, real_model_routes: false,
      firewall_changes: false, cleanup_or_identity_deletion: false, physical_two_pc_claim: false },
    limitations: ["No AI request is submitted; AI correctness and relay are not certified.",
      "Test traffic and advertisements use 127.0.0.2/.3; the original production listener remains 0.0.0.0, not confined to loopback. Fresh synthetic identities, original TLS and owner approval still apply.",
      "Native dialogs require real CUA operation plus nonce receipt; no picker grant is synthesized.",
      "This communication suite is not a formal release upgrade/owner-continuity or full UI acceptance.",
      "On Unknown the runner retains live process/output observation handles and may remain running; no timeout authorizes termination."] };
  await writeFile(resolve(paths.root, "inputs.json"), JSON.stringify({ plan, inputs: paths.inputs, copied_resources: paths.copied_resources }, null, 2) + "\n", { flag: "wx" });
  const appendCommand = (value) => appendFileSync(resolve(paths.root, "commands.jsonl"), JSON.stringify(value) + "\n");
  let tail = Promise.resolve();
  const persist = (stage) => {
    appendFileSync(resolve(paths.root, "events.jsonl"), JSON.stringify({ stage, observed_at_utc: new Date().toISOString(), status: report.status }) + "\n");
    const snapshot = JSON.stringify(report, null, 2) + "\n";
    tail = tail.then(() => writeFile(resolve(paths.root, "report.json"), snapshot));
    return tail;
  };
  const allocated = new Set();
  const context = { plan, paths, report, persist, pause: native.delay, probeTls,
    serverPassword: `Synthetic-server-${nonce()}`,
    port: async () => {
      const value = await native.availablePort();
      need(!allocated.has(value), "port_reuse_refused"); allocated.add(value); return value;
    },
    call: async (peer, name, command, payload, { activeDialog = null } = {}) => {
      if (activeDialog !== null) need(report.dialogs.includes(activeDialog) && activeDialog.operation === "native_save"
        && activeDialog.outcome === "pending" && name === "beichen_conversation_file_download", "dialog_submission_mismatch");
      need(!hasUnknown(report, activeDialog), "prior_unknown_forbids_new_submission");
      try {
        const original = native.invoke(peer.session ?? peer, name, command, payload);
        original.catch(() => {});
        if (activeDialog !== null) {
          activeDialog.native_command_id = peer.record.commands.at(-1)?.command_id ?? null;
          await persist("original_save_command_bound_to_cua_waitpoint");
        }
        return await original;
      }
      finally {
        const row = peer.record.commands.at(-1);
        if (row) appendCommand({ kind: "native_observation", peer: peer.label, ...row });
        await persist("original_native_call_observed");
      }
    },
    dialogTicket: async (peer, operation, expectedPaths) => {
      need(!hasUnknown(report), "prior_unknown_forbids_new_dialog");
      const step = { schema_version: 1, nonce: nonce(), peer: peer.label, operation, expected_paths: expectedPaths,
        outcome: "pending", owned_pid: peer.owned.row.pid, window: "main", native_return_observed: false };
      report.dialogs.push(step);
      await writeFile(resolve(paths.root, "dialogs", `${step.nonce}.request.json`), JSON.stringify(step, null, 2) + "\n", { flag: "wx" });
      await persist("cua_dialog_waitpoint_created");
      console.log(JSON.stringify({ kind: "cua_dialog_waitpoint", nonce: step.nonce, peer: peer.label, operation,
        expected_paths: expectedPaths, receipt: resolve(paths.root, "dialogs", `${step.nonce}.receipt.json`),
        receipt_template: { schema_version: 1, nonce: step.nonce, peer: peer.label, operation, status: "completed", selected_paths: expectedPaths },
        instruction: "Operate the original owned App OS dialog, then write the matching receipt; do not operate authentication or security permission UI." }));
      return step;
    },
    cuaReceipt: (step) => waitForCuaReceipt(resolve(paths.root, "dialogs", `${step.nonce}.receipt.json`), step),
  };
  const peers = [];
  await persist("fresh_fixture_created_no_app_started");
  try {
    process.env.YICHEN_PLAYWRIGHT_PACKAGE = plan.playwright_package;
    native.assertNativePrerequisites();
    for (const descriptor of paths.peers) {
      const peer = { ...descriptor, record: { label: descriptor.label, executable: descriptor.executable,
        data_root: descriptor.dataRoot, commands: [] } };
      peers.push(peer); report.peers.push(peer.record);
      attachCommandJournal(peer, appendCommand);
      const port = await context.port();
      peer.record.debug_endpoint = { host: "127.0.0.1", port, app_url: "http://tauri.localhost/" };
      peer.owned = native.startOwned(peer.executable, [], { cwd: peer.installation, env: childEnvironment(plan, peer, port) }, peer.directory, "app");
      peer.record.process = peer.owned.row;
      peer.session = await native.connectNative(port, peer.record, peer.owned, "http://tauri.localhost/");
      peer.page = peer.session.page;
      peer.session.label = peer.label;
      peer.session.persistObservation = async () => {
        appendCommand({ kind: "late_original_observation", peer: peer.label, commands: peer.record.commands });
        await persist("late_original_native_observation");
      };
      await configureIdentity(context, peer);
      await initializeServer(context, peer);
      await assertNoEnabledModelRoutes(context, peer);
      await persist("normally_authenticated_peer_ready");
    }
    const [host, guest] = peers;
    need(host.identity.person_id !== guest.identity.person_id && host.identity.personal_workspace_id !== guest.identity.personal_workspace_id,
      "independent_identities_required");
    const joined = await joinApprovedServer(context, host, guest);
    report.normal_approval = joined;
    const fixtures = { "host-to-guest": await prepareCommunicationFixtures(context, host), "guest-to-host": await prepareCommunicationFixtures(context, guest) };
    const endpoint = (peer, localHost, memberId) => ({ endpoint: peer.endpoint, peer, dataRoot: peer.dataRoot,
      downloads: peer.downloads, identity: peer.identity, localHost, memberId });
    report.cases = await runServerCommunicationCases({ workspace: options.workspace, fixtureRoot: paths.root,
      workspaceId: joined.workspaceId, host: endpoint(host, true, joined.hostMemberId), guest: endpoint(guest, false, joined.guestMemberId),
      fixtures, invoke: context.call, saveFile: (request) => saveCommunicationFile(context, request) });
    await persist("original_communication_cases_observed");
  } catch (reason) {
    report.status = hasUnknown(report) || reason.unknown === true ? "HOLD" : "failed";
    report.failure = { code: /^mainline_two_client\.[a-z_]+$/u.test(reason.message ?? "") ? reason.message : "mainline_two_client.original_case_or_native_failure",
      original_submissions_preserved: true, business_retry_performed: false };
    await persist("case_failure_retained");
  }
  await settleOwnedPeers(report, peers, { normalExit: native.normalExit, waitForOwnedCompletion: native.waitForOwnedCompletion,
    observeScopedCold: native.observeScopedCold, persist });
  return report;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    const result = await runMainlineTwoClient(parseArguments(process.argv.slice(2)));
    console.log(JSON.stringify({ status: result.status, scope: result.scope, report: resolve(result.root, "report.json") }));
    process.exitCode = result.status === "passed" ? 0 : 2;
  } catch (reason) {
    console.error(/^mainline_two_client\.[a-z_]+$/u.test(reason.message ?? "") ? reason.message : "mainline_two_client.preflight_or_evidence_failure");
    process.exitCode = 2;
  }
}
