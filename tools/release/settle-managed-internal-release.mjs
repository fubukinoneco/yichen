/** Read-only closure of one late original transaction; never resumes owner acceptance. */
import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual as equal } from "node:util";
import { validatePreview, validateAttempt, validateCommit, verifyBackup } from "./verify-internal-release-update.mjs";
import { validateOriginalCompletion } from "./continue-committed-internal-release.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const HEX = /^[0-9a-f]{64}$/;
const BASE = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
const SOURCE = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
const SOURCE_MANIFEST = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
const TARGET = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73";
export const TERMINAL_KIND = "internal_release_managed_late_terminal_settlement";
const need = (value, code) => { if (!value) throw Object.assign(new Error(code), { code: `late_terminal.${code}` }); };
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const key = (path) => resolve(path.replace(/^\\\\\?\\(?=[A-Za-z]:\\)/, "")).toLowerCase();
const same = (left, right) => typeof left === "string" && typeof right === "string" && key(left) === key(right);
const inside = (root, path) => { const part = relative(root, path); return part && part !== ".." && !part.startsWith(`..${sep}`) && !isAbsolute(part); };
const exitOk = (value) => value?.code === 0 && value.signal === null
  || value?.status === "exited" && value.natural_exit_code === 0 && value.timed_out === false;
export const zeroBusinessCounters = () => ({ installer_starts: 0, app_starts: 0, identity_creates: 0,
  seed_replays: 0, native_calls: 0, model_calls_issued: 0, business_retries: 0, normal_exit_dispatches: 0 });

function sourcePaths(original, workspace) {
  const paths = { installation: resolve(original.installation), data: resolve(original.data),
    backup: resolve(original.backup_root) };
  need(inside(join(workspace, ".validation"), paths.installation)
    && same(paths.data, join(paths.installation, "data")), "installation_scope_invalid");
  return paths;
}

export function validateOriginalHold(original, originalRoot, workspace = ROOT) {
  need(original?.schema_version === 1 && original.kind === "internal_release_managed_notebook_update"
    && original.status === "HOLD_failed_or_unknown_no_replay" && original.stage === "original_commit_observation_started"
    && equal(original.failure, { code: "internal_update.observation_unknown" }) && original.commit == null,
  "original_hold_not_exact_observation_timeout");
  need(original.seals?.baseline_build === SOURCE && original.seals.baseline_manifest_sha256 === SOURCE_MANIFEST
    && original.seals.candidate_build === TARGET && HEX.test(original.seals.candidate_manifest_sha256 ?? "")
    && HEX.test(original.seals.installer_sha256 ?? "") && HEX.test(original.attempt?.session_id ?? "")
    && original.managed_source?.installation_base_build_id === BASE
    && original.managed_source.source_activation?.base_build_id === BASE
    && original.managed_source.source_activation.active_build_id === SOURCE
    && original.persistent_catalog?.transition_scope === "same_contract"
    && original.persistent_catalog.source_target_equal === true, "exact_source_target_required");
  need(original.counters?.original_update_attempts === 1 && original.counters.business_retries === 0
    && original.counters.model_calls_issued === 0 && original.counters.identity_creates === 1
    && original.counters.notebook_commits === 1 && original.managed_notebook?.after == null
    && original.installed_cpu_speech == null && exitOk(original.baseline_natural_exit)
    && equal(original.baseline_exit_acknowledgement, { kind: "acknowledged", accepted: true }), "original_execution_scope_changed");
  const paths = sourcePaths(original, workspace);
  need(same(paths.backup, join(originalRoot, "backup")), "original_backup_scope_invalid");
  const expected = { managedSource: {}, baselineBuildId: SOURCE, baselineManifestSha256: SOURCE_MANIFEST,
    buildId: TARGET, manifestSha256: original.seals.candidate_manifest_sha256,
    installerSha256: original.seals.installer_sha256, installationBaseBuildId: BASE,
    sourceActivation: original.managed_source.source_activation,
    sourceProgramRoot: join(paths.installation, "releases", SOURCE), ownerCatalogTransition: "same_contract" };
  return { paths, expected };
}

export function validateLateAppExit(value, original, originalReference, sessionId, paths) {
  const target = value?.target_process;
  need(value?.schema_version === 1 && value.kind === "internal_release_managed_late_app_normal_exit" && value.status === "passed"
    && equal(value.original_hold, originalReference) && value.session_id === sessionId && value.original_hold_unchanged === true
    && value.normal_exit_dispatches === 1 && value.identity_login_calls === 0
    && value.authenticated_owner_readback_performed === false && value.original_controller_stdout_eof_observed === false
    && equal(value.exit_acknowledgement, { kind: "acknowledged", accepted: true })
    && value.natural_exit?.status === "exited" && exitOk(value.natural_exit),
  "independent_app_exit_unproven");
  need(Number.isSafeInteger(target?.pid) && target.pid > 0 && /^[1-9][0-9]*$/.test(target.creation_ticks_utc ?? "")
    && same(target.executable, join(paths.installation, "releases", TARGET, "yichen.exe"))
    && value.installed_binding?.source === "sealed_installed_manifest_and_executable_plus_exact_os_process"
    && value.installed_binding.build_id === TARGET
    && same(value.installed_binding.program_root, dirname(target.executable))
    && same(value.installed_binding.installation_root, paths.installation) && same(value.installed_binding.data_root, paths.data)
    && value.auth_observation?.phase === "locked"
    && value.auth_observation.identity_count === original.managed_registration?.identity_count_after
    && value.auth_observation.data_binding?.person_id === original.managed_registration.person_id
    && same(value.auth_observation.data_binding.package_path,
      join(paths.data, "identities", original.managed_registration.person_id, "formal.yid")),
  "independent_app_identity_binding_changed");
}

async function ordinary(path, directory = false) {
  const info = await lstat(path);
  need(!info.isSymbolicLink() && (directory ? info.isDirectory() : info.isFile() && info.nlink === 1)
    && same(await realpath(path), path), "ordinary_path_required");
  return info;
}

async function chain(root, path) {
  need(same(root, path) || inside(root, path), "path_outside_scope");
  await ordinary(root, true);
  let current = root;
  for (const part of relative(root, path).split(sep).filter(Boolean)) { current = join(current, part); await ordinary(current, true); }
}

export async function collectLateTerminal(originalReference, appExitReference, { workspace = ROOT } = {}) {
  workspace = resolve(workspace);
  const validation = join(workspace, ".validation"), references = {}, loaded = new Map();
  async function load(path, name, expectedHash = null) {
    path = resolve(path);
    await chain(validation, dirname(path));
    const info = await ordinary(path);
    need(info.size > 0 && info.size <= 128 * 1024 * 1024, "metadata_size_invalid");
    const bytes = await readFile(path), reference = { path, sha256: hash(bytes) };
    need(expectedHash === null || expectedHash === reference.sha256, "pinned_metadata_changed");
    references[name] = reference;
    const value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes).replace(/^\uFEFF/, ""));
    loaded.set(path, reference.sha256);
    return value;
  }
  need([originalReference, appExitReference].every((ref) => ref && equal(Object.keys(ref).sort(), ["path", "sha256"])
    && isAbsolute(ref.path) && HEX.test(ref.sha256 ?? "")), "explicit_pins_required");
  originalReference = { ...originalReference, path: resolve(originalReference.path) };
  appExitReference = { ...appExitReference, path: resolve(appExitReference.path) };
  const original = await load(originalReference.path, "original_hold", originalReference.sha256), root = dirname(resolve(originalReference.path));
  const { paths, expected } = validateOriginalHold(original, root, workspace);
  await chain(validation, paths.installation);
  await chain(validation, paths.backup);
  const plan = validatePreview(await load(join(paths.backup, "installer-preview.json"), "preview"), paths, expected);
  const locator = await load(join(paths.backup, "installer-result.started.json"), "attempt");
  const journalPath = validateAttempt(locator, paths, expected);
  need(equal(plan, original.preview) && equal(locator, original.attempt), "original_intents_changed");
  const commit = await load(join(paths.backup, "installer-result.json"), "commit");
  const journal = await load(journalPath, "journal");
  const descriptor = await load(join(paths.installation, "active-release.json"), "active_descriptor");
  validateCommit(commit, journal, descriptor, plan, locator, paths, expected);
  const exit = await load(join(root, "actual-a02-exe-update.process-exit.json"), "original_installer_exit");
  const output = await load(join(root, "actual-a02-exe-update.output-completion.json"), "original_installer_output");
  const naturalExit = validateOriginalCompletion(exit, original, "process-exit");
  const outputCompletion = validateOriginalCompletion(output, original, "output-completion");
  const app = await load(appExitReference.path, "app_exit", appExitReference.sha256), appRoot = dirname(resolve(appExitReference.path));
  need(appRoot !== root, "independent_app_exit_directory_required");
  validateLateAppExit(app, original, originalReference, locator.session_id, paths);
  const binding = app.installed_binding;
  need(binding.manifest && same(binding.manifest.path, join(dirname(app.target_process.executable), "yichen-release-manifest.json"))
    && binding.manifest.sha256 === original.seals.candidate_manifest_sha256, "installed_manifest_binding_changed");
  const installed = await load(binding.manifest.path, "installed_manifest", binding.manifest.sha256);
  need(installed.build_id === TARGET && HEX.test(binding.executable_sha256 ?? "")
    && installed.program_files?.find((row) => row.path === "yichen.exe")?.sha256 === binding.executable_sha256,
  "installed_executable_binding_changed");
  const correction = app.corrected_readonly_auth_required_observation;
  need(correction && HEX.test(correction.sha256 ?? ""), "readonly_correction_reference_missing");
  const refused = await load(correction.path, "readonly_correction", correction.sha256);
  need(refused.status === "HOLD_failed_or_unknown_no_replay" && refused.normal_exit_dispatches === 0
    && equal(refused.original_hold, originalReference) && equal(refused.target_process, app.target_process)
    && refused.failure?.command === "desktop.version_maintenance" && refused.failure.native_code === "identity.authentication_required"
    && Array.isArray(refused.commands) && refused.commands.length > 0
    && refused.commands.every((row) => row.command === "desktop.version_maintenance"), "readonly_correction_changed");
  need(app.claim && equal(Object.keys(app.claim).sort(), ["path", "sha256"]) && HEX.test(app.claim.sha256 ?? ""), "app_exit_claim_changed");
  const appClaim = await load(app.claim.path, "app_exit_claim", app.claim.sha256);
  need(same(app.claim.path, join(validation, `managed-late-exit-${locator.session_id}.claim.json`))
    && equal(appClaim, { kind: "one_original_managed_app_normal_exit", original_hold: originalReference,
      session_id: locator.session_id, target_process: app.target_process, evidence_root: appRoot, automatic_reclaim_permitted: false }), "app_exit_claim_changed");
  for (const [name, file] of [["ready", "late-managed-a09.watch-ready.json"], ["result", "late-managed-a09.watch-result.json"]]) {
    const ref = app[`exit_watch_${name}`];
    need(ref && same(ref.path, join(appRoot, file)) && HEX.test(ref.sha256 ?? ""), "app_exit_watcher_missing");
    const value = await load(ref.path, `app_exit_watch_${name}`, ref.sha256);
    need(name === "ready" ? equal(value, { status: "pinned", ...app.target_process })
      : equal(value, app.natural_exit) && value.pid === app.target_process.pid, "app_exit_watcher_binding_changed");
  }
  const inventory = await load(join(dirname(journalPath), "backup-inventory.json"), "backup_inventory", journal.inventory_sha256);
  return { original, paths, expected, plan, locator, commit, journal, descriptor, inventory, app,
    references, original_installer_natural_exit: naturalExit, installer_output_completion: outputCompletion,
    async unchanged() {
      for (const [path, sha] of loaded) need(hash(await readFile(path)) === sha, "metadata_changed_during_readback");
    } };
}

export async function settleManaged({ original, appExit, evidenceRoot }, { workspace = ROOT } = {}) {
  workspace = resolve(workspace); evidenceRoot = resolve(evidenceRoot);
  need([original, appExit].every((ref) => ref && isAbsolute(ref.path) && HEX.test(ref.sha256 ?? "")), "explicit_pins_required");
  original = { ...original, path: resolve(original.path) }; appExit = { ...appExit, path: resolve(appExit.path) };
  need(/^i:\\/i.test(workspace) && inside(join(workspace, ".validation"), evidenceRoot)
    && [original, appExit].every((ref) => !same(dirname(resolve(ref.path)), evidenceRoot)
      && !inside(dirname(resolve(ref.path)), evidenceRoot) && !inside(evidenceRoot, dirname(resolve(ref.path)))), "new_evidence_scope_required");
  await chain(join(workspace, ".validation"), dirname(evidenceRoot));
  await mkdir(evidenceRoot);
  const report = { schema_version: 1, kind: TERMINAL_KIND, status: "HOLD_failed_or_unknown_no_replay", stage: "read_only_terminal_preflight",
    original_hold: original, independent_app_exit: appExit, counters: zeroBusinessCounters(),
    original_hold_changed: false, original_identity_relogin_claimed: false, notebook_after_readback_performed: false,
    authenticated_owner_readback_performed: false, current_data_after_app_start_preservation_claimed: false,
    scope: "One original late committed transaction and its cold-stop-to-activation byte preservation; no owner acceptance resumed." };
  try {
    const proof = await collectLateTerminal(original, appExit, { workspace });
    report.session_id = proof.locator.session_id; report.seals = proof.original.seals;
    report.input_evidence = proof.references;
    report.stage = "original_backup_byte_verification";
    const checked = { counters: { path_lstat_calls: 0, path_realpath_calls: 0, file_sha256_calls: 0 }, backup_readback: {} };
    await verifyBackup(dirname(proof.references.journal.path), proof.inventory, checked);
    need(["old-data", "old-program"].every((name) => checked.backup_readback[name]?.files > 0), "nonempty_original_backup_required");
    report.backup_readback = checked.backup_readback;
    report.backup_verification_counters = checked.counters;
    report.commit = proof.commit;
    report.transaction_proof = { phase: proof.commit.phase, data_snapshot_unchanged: true,
      not_first_adoption: true, installation_base_build_id: BASE, previous_active_build_id: SOURCE,
      previous_descriptor: proof.journal.activation.previous, active_descriptor: proof.descriptor,
      inventory_sha256: proof.journal.inventory_sha256 };
    report.original_installer_natural_exit = proof.original_installer_natural_exit;
    report.installer_output_completion = proof.installer_output_completion;
    report.original_installer_observations = { exit: proof.references.original_installer_exit, output: proof.references.original_installer_output };
    await proof.unchanged();
    report.status = "passed"; report.stage = "read_only_terminal_settlement_complete";
  } catch (error) {
    const code = error.gateCode ?? error.code;
    report.failure = { code: /^(?:late_terminal|internal_update|committed_supplement)\.[a-z0-9_]+$/.test(code ?? "")
      ? code : "late_terminal.read_only_evidence_unavailable" };
  }
  report.completed_at_utc = new Date().toISOString();
  await writeFile(join(evidenceRoot, "receipt.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  return report;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const flags = Object.fromEntries(Array.from({ length: (process.argv.length - 2) / 2 }, (_, index) => process.argv.slice(2 + index * 2, 4 + index * 2)));
    need(process.argv.length === 12 && equal(Object.keys(flags).sort(), ["--app-exit-receipt", "--app-exit-sha256", "--evidence-root", "--original-receipt", "--original-sha256"])
      && ["--original-receipt", "--app-exit-receipt", "--evidence-root"].every((flag) => isAbsolute(flags[flag] ?? "")), "arguments_invalid");
    const report = await settleManaged({ original: { path: flags["--original-receipt"], sha256: flags["--original-sha256"] },
      appExit: { path: flags["--app-exit-receipt"], sha256: flags["--app-exit-sha256"] }, evidenceRoot: flags["--evidence-root"] });
    console.log(JSON.stringify({ status: report.status, stage: report.stage, receipt: join(flags["--evidence-root"], "receipt.json"), failure: report.failure }));
    if (report.status !== "passed") process.exitCode = 1;
  } catch (error) { console.error(JSON.stringify({ code: /^late_terminal\.[a-z0-9_]+$/.test(error.code ?? "") ? error.code : "late_terminal.entry_rejected" })); process.exitCode = 1; }
}
