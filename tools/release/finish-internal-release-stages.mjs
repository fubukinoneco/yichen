import { createHash, randomBytes } from "node:crypto";
import { constants } from "node:fs";
import { copyFile, lstat, mkdir, open, readFile, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, join, resolve, sep, toNamespacedPath } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual as equal } from "node:util";
import * as native from "../verify/native-session.mjs";
import * as owners from "../verify/internal-release-owner-readback.mjs";
import { BACKGROUND_ARGUMENTS, requireHiddenMainWindow } from "../verify/native-background-window-20261104.mjs";
import { withoutExternalBeichenRuntime } from "./verify-internal-release-update.mjs";
import { validateCommittedOriginal, validateOriginalCompletion, validateRetainedTransactionMetadata } from "./continue-committed-internal-release.mjs";

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
export const A08 = Object.freeze({ build_id: "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
  manifest_sha256: "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea",
  installer_sha256: "11d81a9bba968299f53eed5e794989ab2ad36a7c49bd3cf8bcbd1e7b63b69d7d",
  worker_sha256: "9504861b8390116ce5e35f6ec5e0e87ced08f1b4196ab84a19f512f56564dd19" });
const WORKER = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py";
const PYTHON = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe";
const HEX = /^[a-f0-9]{64}$/;
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const key = (path) => toNamespacedPath(resolve(path)).toLowerCase();
const inside = (root, path) => key(path).startsWith(key(root) + sep);
const need = (fact, code) => { if (!fact) throw new Error(`split_acceptance.${code}`); };
const pick = (value, fields) => Object.fromEntries(fields.filter((field) => value?.[field] !== undefined).map((field) => [field, value[field]]));
const exitOk = (value) => value?.code === 0 && value.signal === null || value?.status === "exited" && value.natural_exit_code === 0;
const ordinary = (path) => /^\\\\\?\\[a-z]:\\/i.test(path) ? path.slice(4) : path;

async function plain(path, directory = false) {
  path = ordinary(path);
  need(isAbsolute(path), "absolute_path_required");
  for (let current = resolve(path);; current = dirname(current)) {
    const info = await lstat(current);
    need(!info.isSymbolicLink() && key(await realpath(current)) === key(current), "plain_owned_path_required");
    if (current === resolve(path)) need(directory ? info.isDirectory() : info.isFile() && info.nlink === 1, "ordinary_file_or_directory_required");
    else need(info.isDirectory(), "ordinary_parent_required");
    if (dirname(current) === current) break;
  }
}
async function absent(path) {
  try { await lstat(path); return false; } catch (error) { if (error.code === "ENOENT") return true; throw error; }
}
async function evidence(path, root = join(ROOT, ".validation"), limit = 64 * 1024 * 1024) {
  path = resolve(ordinary(path));
  need(inside(root, path), "evidence_scope_invalid");
  await plain(path);
  const before = await lstat(path);
  need(before.size <= limit, "evidence_size_invalid");
  const bytes = await readFile(path), after = await lstat(path);
  need(bytes.length === before.size && after.size === before.size && after.mtimeMs === before.mtimeMs && after.ino === before.ino,
    "evidence_changed_during_read");
  return { reference: { path, sha256: hash(bytes) }, bytes, value: JSON.parse(bytes.toString("utf8")) };
}
async function pinned(reference, root) {
  need(reference && HEX.test(reference.sha256 ?? ""), "evidence_pin_required");
  const result = await evidence(reference.path, root);
  need(result.reference.sha256 === reference.sha256, "evidence_pin_changed");
  return result;
}
export async function claim(path, value) {
  const file = await open(path, "wx");
  try { await file.writeFile(JSON.stringify(value, null, 2) + "\n"); await file.sync(); } finally { await file.close(); }
  return { path, sha256: hash(await readFile(path)) };
}

export function validateHistoricalStages(original, supplement) {
  need(original.status === "HOLD_failed_or_unknown_no_replay" && original.commit?.outcome === "committed"
    && original.commit.phase === "activated_without_data_migration" && original.counters?.original_update_attempts === 1
    && original.backup_readback?.["old-data"]?.files > 0 && original.backup_readback?.["old-program"]?.files > 0,
  "original_nonempty_committed_transaction_required");
  need(equal(pick(original.seals, ["candidate_build", "candidate_manifest_sha256", "installer_sha256"]), {
    candidate_build: A08.build_id, candidate_manifest_sha256: A08.manifest_sha256, installer_sha256: A08.installer_sha256 }), "original_artifact_changed");
  need(supplement.kind === "internal_release_committed_acceptance_supplement" && supplement.schema_version === 1
    && supplement.status === "HOLD_failed_or_unknown_no_replay" && supplement.stage === "installed_cpu_speech"
    && equal(supplement.failure, { code: "internal_update.owner_hook_failed", owner_code: "owner_readback.cpu_speech_failed_no_replay" })
    && equal(supplement.counters, { installer_starts: 0, identity_creates: 0, seed_replays: 0, business_retries: 0, new_readback_tasks: 1 })
    && supplement.original_hold_unchanged === true, "historical_subphases_not_eligible");
  const binding = supplement.original_binding, after = supplement.owner_readback?.after, preservation = supplement.readonly_preservation;
  need(binding?.validated === true && binding.candidate_build_id === A08.build_id && binding.installer_sha256 === A08.installer_sha256
    && binding.session_id === original.commit.session_id && binding.source_build_id === original.seals.baseline_build
    && equal(binding.target_process, original.updated_process) && key(binding.data_root) === key(original.data), "original_binding_changed");
  need(preservation?.status === "passed" && preservation.kind === "committed_owner_readonly_preservation"
    && preservation.business_mutations === 0 && preservation.all_original_public_configuration_compared_before_test_changes === true
    && equal(preservation.original_binding, binding)
    && after?.kind === "internal_release_owner_readback" && after.status === "passed" && after.state === "readback_completed"
    && after.conversation?.acknowledged === true && after.conversation.local_provider_calls === 5 && after.conversation.real_provider_calls === 0
    && after.conversation.request_id !== original.owner_readback.before.conversation.request_id
    && equal(after.registered_catalog, original.owner_readback.before.registered_catalog)
    && equal(after.candidate_files, original.owner_readback.before.candidate_files), "historical_owner_stages_required");
  const identity = after.native_persistent_owners?.normal_identity;
  need(identity?.build_id === A08.build_id && equal(identity.process, binding.target_process)
    && ["person_id", "device_id", "workspace_id"].every((field) => identity[field]
      === original.owner_readback.before.native_persistent_owners.normal_identity[field]), "historical_identity_changed");
  const cpu = supplement.installed_cpu_speech;
  need(cpu?.status === "failed" && cpu.automatic_retries === 0 && cpu.prewarm_calls === 0 && cpu.attempts?.length === 1
    && cpu.http_failure?.http_status === 409 && cpu.http_failure.path === "/api/test/speech/synthesize"
    && cpu.http_failure.outcome === "rejected", "original_cpu_failure_not_terminal");
  return { original_identity: pick(identity, ["person_id", "device_id", "workspace_id"]), target: binding.target_process,
    reused: ["original_nonempty_transaction_backup_and_commit", "original_owner_preservation", "one_new_conversation_readback"],
    original_status: original.status, supplement_status: supplement.status, original_upgraded_instance_cpu_verified: false,
    known_deferred_issue: "deep_installation_native_extension_import_failure", original_notebook_auth_epoch_compared: false };
}

export async function readHistoricalActiveDescriptor(original, supplement, workspace = ROOT,
  { frozenActiveDescriptor = null, managedEvidenceRoot = null } = {}) {
  const validation = join(workspace, ".validation"), reference = supplement.input_evidence?.original_active_descriptor;
  const descriptorPath = join(resolve(original.installation), "active-release.json");
  need(reference && equal(Object.keys(reference).sort(), ["path", "sha256"])
    && key(reference.path) === key(descriptorPath) && HEX.test(reference.sha256 ?? ""), "historical_descriptor_pin_required");
  if (frozenActiveDescriptor === null && managedEvidenceRoot === null) return pinned(reference, validation);
  need(frozenActiveDescriptor && managedEvidenceRoot && isAbsolute(managedEvidenceRoot)
    && inside(validation, managedEvidenceRoot) && equal(Object.keys(frozenActiveDescriptor).sort(), ["path", "sha256"])
    && key(frozenActiveDescriptor.path) === key(join(managedEvidenceRoot, "source-active-release.json"))
    && frozenActiveDescriptor.sha256 === reference.sha256, "managed_frozen_descriptor_scope_invalid");
  const snapshot = await pinned(frozenActiveDescriptor, validation);
  return { ...snapshot, reference: { ...reference } };
}

export async function inspectHistory(originalReference, supplementReference, workspace = ROOT, options = {}) {
  const validation = join(workspace, ".validation"), old = await pinned(originalReference, validation), later = await pinned(supplementReference, validation);
  const original = old.value, supplement = later.value, summary = validateHistoricalStages(original, supplement), oldRoot = dirname(originalReference.path);
  need(equal(supplement.original_binding.original_receipt, old.reference), "original_receipt_binding_changed");
  const retainedNames = ["original_receipt", "before_receipt", "before_owner_responses", "before_native_responses", "after_failure",
    "original_conversation_intents", "original_native_intents", "original_preview", "original_locator", "original_commit", "original_journal",
    "original_active_descriptor", "selected_manifest", "original_installer_exit", "original_installer_diagnostic", "original_installer_diagnostic_log"];
  need(equal(Object.keys(supplement.input_evidence ?? {}).sort(), [...retainedNames].sort()), "historical_input_closure_incomplete");
  const retainedDescriptor = await readHistoricalActiveDescriptor(original, supplement, workspace, options);
  for (const [name, reference] of Object.entries(supplement.input_evidence)) {
    if (name === "original_active_descriptor") continue; // The one retained fact was pinned live or through its exact same-byte snapshot.
    if (["original_conversation_intents", "original_native_intents", "original_installer_diagnostic_log"].includes(name)) {
      need(inside(validation, reference.path) && HEX.test(reference.sha256 ?? ""), "historical_input_scope_invalid");
      await plain(reference.path); need(hash(await readFile(reference.path)) === reference.sha256, "historical_input_changed");
    } else await pinned(reference, validation);
  }
  const references = { original: old.reference, supplement: later.reference };
  const load = async (name, path) => { const item = await evidence(path, validation); references[name] = item.reference; return item.value; };
  const before = await load("before", join(oldRoot, "owner-readback-before.json"));
  const beforeResponses = await load("before_responses", before.owner_response_artifact);
  const nativeBefore = await load("native_before", before.native_owner_response_artifact);
  const failure = await load("original_owner_failure", join(oldRoot, "owner-readback-after-failed.json"));
  const intentPath = join(oldRoot, "owner-conversation-intents.jsonl");
  await plain(intentPath);
  const intents = (await readFile(intentPath, "utf8")).trim().split(/\r?\n/).filter(Boolean).map(JSON.parse);
  validateCommittedOriginal(original, failure, before, nativeBefore, intents);
  const laterRoot = dirname(supplementReference.path);
  const proof = await load("preservation", join(laterRoot, "owner-preservation-readonly.json"));
  need(equal(proof, supplement.readonly_preservation), "preservation_receipt_changed");
  const observed = await load("preservation_responses", proof.owner_response_artifact);
  const memory = owners.assertFormalMemoryPreserved(beforeResponses.responses.native_source_projection, observed.responses.native_source_projection);
  const saved = owners.assertSavedOwnerConfiguration(beforeResponses.responses.saved_user_configuration, observed.responses.saved_user_configuration);
  need(equal(beforeResponses.responses.native_registered_definition, observed.responses.native_registered_definition), "registered_definition_changed");
  const after = await load("after", join(laterRoot, "owner-readback-after.json"));
  need(equal(after, supplement.owner_readback.after), "after_receipt_changed");
  const nativeAfter = await load("native_after", after.native_owner_response_artifact);
  need(nativeAfter.status === "passed" && equal(nativeAfter.identity, after.native_persistent_owners.normal_identity), "native_after_changed");
  const claimReference = supplement.continuation_claim;
  const claimed = await pinned(claimReference, validation);
  need(claimed.value.kind === "one_committed_acceptance_attempt_claim_not_result"
    && equal(claimed.value.original_binding, supplement.original_binding) && key(claimed.value.supplement_root) === key(laterRoot)
    && claimed.value.automatic_reclaim_permitted === false, "original_claim_changed");
  references.original_claim = claimed.reference;
  const paths = { installation: resolve(original.installation), data: resolve(original.data), backup: resolve(original.backup_root) };
  const plan = await load("preview", join(paths.backup, "installer-preview.json"));
  const locator = await load("locator", join(paths.backup, "installer-result.started.json"));
  const completion = await load("commit", join(paths.backup, "installer-result.json"));
  const journal = await load("journal", locator.journal_path);
  const descriptor = retainedDescriptor.value;
  references.descriptor = retainedDescriptor.reference;
  validateRetainedTransactionMetadata(original, { plan, locator, completion, journal, descriptor }, paths);
  const inventoryPath = join(dirname(locator.journal_path), "backup-inventory.json");
  const inventory = await evidence(inventoryPath, validation, 128 * 1024 * 1024);
  need(inventory.reference.sha256 === journal.inventory_sha256, "original_backup_inventory_changed");
  references.backup_inventory = inventory.reference;
  return { original, supplement, summary: { ...summary, memory_projection_upgrade: memory,
    persona_runtime_observation: saved.persona_runtime_observation, derived_account_binding_refreshes: saved.derived_account_binding_refreshes }, references };
}

export function validateFreshTarget(target) {
  need(target && Object.keys(target).sort().join(",") === "build_id,installer_sha256,manifest_sha256,worker_sha256"
    && Object.values(target).every((value) => typeof value === "string" && HEX.test(value)), "explicit_fresh_target_pins_required");
  return target;
}

export async function inspectFresh(reference, workspace = ROOT, { unstarted = true, target = null } = {}) {
  const expected = target ? validateFreshTarget(target) : A08;
  const item = await pinned(reference, join(workspace, ".validation")), fresh = item.value;
  const installation = resolve(fresh.installed_program ?? "");
  need(fresh.kind === "internal_release_fresh_acceptance" && fresh.status === "passed" && fresh.build_id === expected.build_id
    && fresh.manifest_sha256 === expected.manifest_sha256 && fresh.installer_sha256 === expected.installer_sha256
    && fresh.application_starts === 0 && fresh.old_data_inherited === false
    && key(installation) === key(join(target ? dirname(item.reference.path) : join(workspace, ".validation/u011-target-a04"), "installed-baseline")),
  target ? "exact_unstarted_target_fresh_required" : "exact_unstarted_a04_fresh_required");
  need(equal(fresh.steps.map((row) => [row.name, row.natural_exit_code]), [
    ["fresh-install", 0], ["existing-target-refusal", 2], ["installed-inventory", 0], ["cpu-required-files", 0]]), "fresh_gates_incomplete");
  await plain(installation, true);
  if (unstarted) for (const name of ["data", "active-release.json", "active-release.next.json", "releases"])
    need(await absent(join(installation, name)), "fresh_fixture_already_started_or_managed");
  const manifest = await evidence(join(installation, "yichen-release-manifest.json"), installation);
  need(manifest.reference.sha256 === expected.manifest_sha256 && manifest.value.build_id === expected.build_id, "installed_manifest_changed");
  const entries = new Map(manifest.value.program_files.map((row) => [row.path, row]));
  const critical = {};
  for (const name of ["yichen.exe", WORKER, PYTHON]) {
    const file = join(installation, name); await plain(file);
    const bytes = await readFile(file), lock = entries.get(name);
    need(lock && bytes.length === lock.size_bytes && hash(bytes) === lock.sha256, "installed_critical_payload_changed");
    critical[name] = lock;
  }
  need(critical[WORKER].sha256 === expected.worker_sha256, target ? "explicit_target_worker_required" : "original_a08_worker_required");
  const nativePaths = manifest.value.program_files.filter((row) => row.path.startsWith(dirname(PYTHON).replaceAll("\\", "/") + "/") && /\.(dll|pyd)$/i.test(row.path))
    .map((row) => ({ path: row.path, code_units: join(installation, row.path).length })).sort((left, right) => right.code_units - left.code_units);
  need(nativePaths.length > 0, "native_path_inventory_missing");
  return { fresh, reference: item.reference, installation, data: join(installation, "data"), critical, target: expected,
    path_observation: { program_root: installation, scope: "sealed_python_native_inventory_projection_for_this_flat_root_only",
      native_file_count: nativePaths.length, longest: nativePaths[0], inference_or_other_installation_paths_proved: false } };
}

export function normalEnvironment(data, profile, port, nativeApi = native) {
  const result = withoutExternalBeichenRuntime(nativeApi.nativeEnvironment(data, profile, port));
  for (const name of Object.keys(result)) if (name.toUpperCase() === "YICHEN_DATA_ROOT") delete result[name];
  return result;
}
const commandSet = new Set(["identity.auth_status", "identity.create", "identity.confirm_backup", "desktop.version_maintenance", "beichen.frontend_embed_info"]);
function callFor(peer, nativeApi, settlement = false) {
  return (name, command, payload) => {
    need(commandSet.has(command) && (!settlement || !["identity.create", "identity.confirm_backup"].includes(command)), "native_command_out_of_scope");
    return nativeApi.invoke(peer, name, command, payload);
  };
}
async function normalIdentity(call, expected, program, installation, data, nativeApi, buildId = A08.build_id) {
  const auth = await call("identity_auth_status", "identity.auth_status", {});
  need(auth.phase === "authenticated" && auth.session_kind === "formal_device" && auth.person_id === expected.person_id
    && auth.device_id === expected.device_id && /^[a-f0-9]{32}$/.test(auth.personal_workspace_id ?? ""), "normal_identity_mismatch");
  const version = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
  need(version.release?.build_id === buildId && key(version.program_root) === key(program)
    && key(version.installation_root) === key(installation) && key(version.data_root) === key(data) && version.pending === null, "normal_process_roots_mismatch");
  return { person_id: auth.person_id, device_id: auth.device_id, workspace_id: auth.personal_workspace_id,
    process: await nativeApi.findOwnedProcess(join(program, "yichen.exe")) };
}
async function waitOutput(history, report, nativeApi) {
  const oldRoot = dirname(history.references.original.path), deadline = Date.now() + 30_000;
  const exitPath = join(oldRoot, "actual-a02-exe-update.process-exit.json"), outputPath = join(oldRoot, "actual-a02-exe-update.output-completion.json");
  const exit = await evidence(exitPath);
  report.original_installer_natural_exit = validateOriginalCompletion(exit.value, history.original, "process-exit");
  for (;;) {
    try {
      const output = await evidence(outputPath);
      report.installer_output_completion = validateOriginalCompletion(output.value, history.original, "output-completion");
      report.original_installer_observations = { exit: exit.reference, output: output.reference }; return;
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      need(Date.now() < deadline, "original_installer_output_unproved"); await nativeApi.delay(250);
    }
  }
}

export async function settleOriginal(context, history, { nativeApi = native } = {}) {
  const { report, root, workspace, port, persist } = context;
  const original = history.original, target = history.summary.target;
  need(equal(await nativeApi.findOwnedProcess(target.executable), target), "original_process_not_live");
  const peer = context.peer = await nativeApi.connectNative(port, report), call = callFor(peer, nativeApi, true);
  const observed = await normalIdentity(call, history.summary.original_identity, dirname(target.executable), original.installation, original.data, nativeApi);
  need(equal(observed.process, target) && equal(pick(observed, ["person_id", "device_id", "workspace_id"]), history.summary.original_identity), "original_identity_changed");
  report.normal_identity = observed;
  const sid = original.commit.session_id; need(HEX.test(sid), "session_id_invalid");
  report.settlement_claim = await claim(join(workspace, ".validation", `original-settlement-${sid}.claim.json`), {
    schema_version: 1, kind: "one_original_instance_normal_exit_claim", history: history.references,
    target, evidence_root: root, automatic_reclaim_permitted: false });
  await persist();
  await nativeApi.normalExit(peer, root, "original-a08-settlement", target, async () => {
    report.counters.normal_exit_dispatches++; await persist();
  });
  need(report.exit_acknowledgement?.kind === "acknowledged" && report.exit_acknowledgement.accepted === true
    && exitOk(report.natural_exit), "original_normal_exit_unproved");
  context.peer = null; report.cdp_disconnected = true;
  await waitOutput(history, report, nativeApi);
}

export async function runFreshCpu(context, history, fresh, settlementReference, { nativeApi = native, ownerApi = owners } = {}) {
  const { report, root, workspace, persist } = context;
  if (history) {
  const settlement = await pinned(settlementReference, join(workspace, ".validation"));
  need(settlement.value.kind === "internal_release_original_instance_settlement" && settlement.value.status === "passed"
    && equal(settlement.value.history, history.references) && exitOk(settlement.value.natural_exit)
    && equal(settlement.value.exit_acknowledgement, { kind: "acknowledged", accepted: true })
    && settlement.value.installer_output_completion?.complete === true, "original_settlement_required");
  report.settlement = settlement.reference;
  } else need(equal(validateFreshTarget(context.target), fresh.target), "explicit_fresh_target_pins_required");
  report.first_start_claim = await claim(join(workspace, ".validation", `fresh-cpu-${fresh.reference.sha256}.claim.json`), {
    schema_version: 1, kind: history ? "one_fresh_a08_cpu_attempt_claim" : "one_independent_fresh_cpu_attempt_claim", fresh: fresh.reference,
    evidence_root: root, automatic_reclaim_permitted: false });
  await persist();
  const port = await nativeApi.availablePort(), executable = join(fresh.installation, "yichen.exe");
  report.debug_port = port;
  report.counters.app_starts++;
  await persist();
  report.launch_arguments = [...BACKGROUND_ARGUMENTS];
  const owned = context.owned = nativeApi.startOwned(executable, [...BACKGROUND_ARGUMENTS], { cwd: fresh.installation,
    env: normalEnvironment(fresh.data, join(root, "profile-fresh-cpu"), port, nativeApi) }, root, history ? "fresh-a08-cpu-app" : "fresh-cpu-app");
  report.processes.push(owned.row);
  const peer = context.peer = await nativeApi.connectNative(port, report, owned, "http://tauri.localhost/"), call = callFor(peer, nativeApi);
  const closeOwned = async (label, target) => {
    await nativeApi.normalExit(peer, root, label, target, async () => {
      report.counters.normal_exit_dispatches++; await persist();
    });
    need(exitOk(report.natural_exit) && equal(report.exit_acknowledgement, { kind: "acknowledged", accepted: true }), "fresh_normal_exit_unproved");
    context.peer = null; report.cdp_disconnected = true;
    report.application_output_completion = await nativeApi.waitForOwnedCompletion(owned, { timeoutMs: 30000 });
    need(report.application_output_completion.complete === true && report.application_output_completion.timed_out === false
      && equal(report.application_output_completion.missing_facts, []), "fresh_application_output_incomplete");
  };
  const hidden = (phase) => requireHiddenMainWindow(peer, report, phase, { persist,
    onVisible: () => closeOwned(history ? "fresh-a08-cpu-visible-exit" : "fresh-cpu-visible-exit", owned.row) });
  await hidden("cdp_ready");
  const initial = await call("identity_auth_status", "identity.auth_status", {});
  need(initial.phase === "locked" && initial.identity_count === 0 && !initial.person_id && !initial.device_id, "fresh_identity_state_required");
  report.counters.identity_creates++;
  await persist();
  const created = await call("identity_create", "identity.create", { account_name: `internal-cpu-${randomBytes(8).toString("hex")}`,
    display_name: "Synthetic short-layout CPU acceptance", device_name: "Synthetic Windows CPU device",
    passphrase: `Synthetic-CPU-${randomBytes(24).toString("hex")}` });
  need(created.status?.phase === "backup_confirmation_required" && created.device_created === true
    && HEX.test(created.status.person_id ?? "") && /^[a-f0-9]{32}$/.test(created.status.device_id ?? ""), "normal_registration_failed");
  const packagePath = join(fresh.data, "identities", created.status.person_id, "formal.yid");
  need(key(created.package_location) === key(packagePath), "identity_backup_source_invalid");
  await plain(packagePath);
  const packageInfo = await lstat(packagePath); need(packageInfo.size > 0 && packageInfo.size <= 8 * 1024 * 1024, "identity_backup_size_invalid");
  const backup = join(root, "synthetic-cpu-identity-backup.yid");
  await copyFile(packagePath, backup, constants.COPYFILE_EXCL);
  need((await readFile(packagePath)).equals(await readFile(backup)), "identity_backup_changed");
  const confirmed = await call("identity_confirm_backup", "identity.confirm_backup", {});
  need(confirmed.status?.person_id === created.status.person_id && confirmed.status.device_id === created.status.device_id, "normal_confirmation_changed");
  await hidden("identity_confirmed");
  const identity = await normalIdentity(call, created.status, fresh.installation, fresh.installation, fresh.data, nativeApi, fresh.fresh.build_id);
  need(identity.process.pid === owned.row.pid && (!history
    || !equal(pick(identity, ["person_id", "device_id", "workspace_id"]), history.summary.original_identity)), "fresh_owned_identity_required");
  report.application_process = identity.process;
  report.registration = { initial_identity_count: 0, normal_formal_device: true, device_created: true,
    password_persisted: false, backup_outside_data: true, backup_bytes_equal: true,
    identity: pick(identity, ["person_id", "device_id", "workspace_id"]) };
  const ownerContext = { call, native: nativeApi, peer, report, identity: created.status,
    paths: { workspace, root, fixtureRoot: dirname(fresh.installation), installation: fresh.installation, data: fresh.data } };
  await persist();
  await ownerApi.runFreshInstalledCpuSpeech(ownerContext, fresh.reference, history ? {} : { preparePrimary: true, allowDefaultTemplates: true });
  need(report.installed_cpu_speech?.status === "passed", "fresh_cpu_failed_no_replay");
  await closeOwned(history ? "fresh-a08-cpu-exit" : "fresh-cpu-exit", identity.process);
}

export function parseArguments(args) {
  const values = new Map();
  for (let index = 0; index < args.length; index++) {
    const name = args[index]; need(name.startsWith("--") && !values.has(name), "arguments_invalid");
    if (name === "--execute") values.set(name, true);
    else { need(args[index + 1] && !args[index + 1].startsWith("--"), "arguments_invalid"); values.set(name, args[++index]); }
  }
  const allowed = ["--mode", "--original-receipt", "--original-sha256", "--supplement-receipt", "--supplement-sha256",
    "--fresh-receipt", "--fresh-sha256", "--settlement-receipt", "--settlement-sha256", "--evidence-root", "--debug-port", "--execute",
    "--managed-evidence-root", "--frozen-active-descriptor", "--frozen-active-descriptor-sha256",
    "--target-build-id", "--target-manifest-sha256", "--target-installer-sha256", "--target-worker-sha256"];
  need([...values.keys()].every((name) => allowed.includes(name)), "arguments_invalid");
  const mode = values.get("--mode"); need(["history", "settlement", "fresh-cpu"].includes(mode), "mode_invalid");
  const ref = (label) => { const path = values.get(`--${label}-receipt`), sha256 = values.get(`--${label}-sha256`);
    need(typeof path === "string" && HEX.test(sha256 ?? ""), "evidence_pin_required"); return { path: resolve(ROOT, path), sha256 }; };
  const targetFlags = ["--target-build-id", "--target-manifest-sha256", "--target-installer-sha256", "--target-worker-sha256"];
  if (targetFlags.some((name) => values.has(name))) {
    need(mode === "fresh-cpu" && targetFlags.every((name) => values.has(name))
      && values.get("--execute") === true && values.has("--evidence-root")
      && [...values.keys()].every((name) => ["--mode", "--fresh-receipt", "--fresh-sha256", "--evidence-root", "--execute", ...targetFlags].includes(name)),
    "explicit_fresh_target_arguments_invalid");
    return { mode, standaloneFresh: true, fresh: ref("fresh"), root: resolve(ROOT, values.get("--evidence-root")), target: validateFreshTarget({
      build_id: values.get("--target-build-id"), manifest_sha256: values.get("--target-manifest-sha256"),
      installer_sha256: values.get("--target-installer-sha256"), worker_sha256: values.get("--target-worker-sha256") }) };
  }
  const result = { mode, original: ref("original"), supplement: ref("supplement") };
  const frozenFlags = ["--managed-evidence-root", "--frozen-active-descriptor", "--frozen-active-descriptor-sha256"];
  if (frozenFlags.some((name) => values.has(name))) {
    need(mode === "history" && frozenFlags.every((name) => values.has(name))
      && isAbsolute(values.get("--managed-evidence-root")) && isAbsolute(values.get("--frozen-active-descriptor"))
      && HEX.test(values.get("--frozen-active-descriptor-sha256")), "managed_frozen_descriptor_scope_invalid");
    result.historyOptions = { managedEvidenceRoot: values.get("--managed-evidence-root"),
      frozenActiveDescriptor: { path: values.get("--frozen-active-descriptor"), sha256: values.get("--frozen-active-descriptor-sha256") } };
  }
  if (mode === "history") { need(!values.has("--execute"), "history_is_readonly"); return result; }
  need(values.get("--execute") === true && values.has("--evidence-root"), "explicit_execution_required");
  result.root = resolve(ROOT, values.get("--evidence-root"));
  if (mode === "settlement") { result.port = Number(values.get("--debug-port")); need(Number.isInteger(result.port) && result.port > 0 && result.port <= 65535, "debug_port_required"); }
  else { result.fresh = ref("fresh"); result.settlement = ref("settlement"); }
  return result;
}

export async function execute(expected) {
  const history = expected.standaloneFresh ? null : await inspectHistory(expected.original, expected.supplement, ROOT, expected.historyOptions);
  if (expected.mode === "history") return { schema_version: 1, kind: "historical_owner_subphases_validated", summary: history.summary, references: history.references };
  const root = expected.root;
  need(/^i:\\/i.test(root) && inside(join(ROOT, ".validation"), root)
    && (history ? !inside(dirname(expected.original.path), root) && !inside(dirname(expected.supplement.path), root)
      : !inside(dirname(expected.fresh.path), root) && key(root) !== key(dirname(expected.fresh.path))), "independent_evidence_root_required");
  await plain(dirname(root), true); await mkdir(root);
  const report = { schema_version: 1, kind: expected.standaloneFresh ? "internal_release_independent_fresh_cpu_acceptance"
      : expected.mode === "settlement" ? "internal_release_original_instance_settlement" : "internal_release_short_layout_cpu_acceptance",
    status: "HOLD_failed_or_unknown_no_replay", started_at_utc: new Date().toISOString(),
    ...(history ? { history: history.references, historical_acceptance: history.summary, original_receipts_unchanged: true }
      : { target: validateFreshTarget(expected.target), original_upgrade_identity_readback_claimed: false }), commands: [], processes: [],
    counters: { installer_starts: 0, app_starts: 0, identity_creates: 0, seed_replays: 0, model_chat_calls: 0, business_retries: 0, normal_exit_dispatches: 0 },
    limits: expected.standaloneFresh ? ["Independent first-start CPU on this exact installed artifact and flat path only; not CPU or authenticated readback on the separate managed upgrade instance.",
      "No historical upgrade HOLD is promoted or rewritten; publication combination is a separate reviewed decision.",
      "No model chat, prewarm, automatic retry, listening-quality or all-DLL-path claim."] : ["Original upgrade and a03 HOLD are immutable; only their passed owner subphases are reused.",
      "Independent short flat-layout CPU is not CPU on the upgraded App, nor proof for other installation paths.",
      "Deep installation native-extension failure remains a known issue deferred to the next release.",
      "Original notebook auth_epoch was not retained or compared. No listening-quality, all-DLL-path or arbitrary old-build claim."] };
  const persist = () => writeFile(join(root, "session-progress.json"), JSON.stringify(report, null, 2) + "\n");
  const context = { report, root, workspace: ROOT, port: expected.port, persist, ...(expected.standaloneFresh ? { target: expected.target } : {}) };
  try {
    native.assertNativePrerequisites(); await persist();
    if (expected.mode === "settlement") await settleOriginal(context, history);
    else {
      const fresh = await inspectFresh(expected.fresh, ROOT, expected.standaloneFresh ? { target: expected.target } : {});
      report.fresh = fresh.reference; report.path_observation = fresh.path_observation;
      report[expected.standaloneFresh ? "installed_worker" : "original_worker"] = fresh.critical[WORKER];
      await runFreshCpu(context, history, fresh, expected.settlement);
    }
    if (history) need((await pinned(expected.original)).reference.sha256 === expected.original.sha256
      && (await pinned(expected.supplement)).reference.sha256 === expected.supplement.sha256, "original_receipts_changed");
    else await pinned(expected.fresh);
    report.status = "passed";
  } catch (error) {
    report.failure = { code: /^(?:split_acceptance|owner_readback|committed_supplement|native_background)\.[a-z_]+$/.test(error?.message ?? "")
      ? error.message : "split_acceptance.outcome_unknown_no_replay" };
  } finally {
    if (context.peer?.browser) {
      try { await context.peer.browser.close(); report.cdp_disconnected = !context.peer.browser.isConnected(); }
      catch { report.cdp_disconnected = false; }
    }
    report.completed_at_utc = new Date().toISOString();
    await writeFile(join(root, "receipt.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  }
  return report;
}

if (process.argv[1] && key(process.argv[1]) === key(fileURLToPath(import.meta.url))) {
  execute(parseArguments(process.argv.slice(2))).then((result) => {
    console.log(JSON.stringify(result)); if (result.status && result.status !== "passed") process.exitCode = 1;
  }).catch((error) => { console.error(/^split_acceptance\./.test(error?.message ?? "") ? error.message : "split_acceptance.preflight_failed"); process.exitCode = 1; });
}
