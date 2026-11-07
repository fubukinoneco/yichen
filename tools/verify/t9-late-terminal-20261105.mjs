import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual as equal } from "node:util";
import { classifyOwnerCatalogTransition, pathKey, REVIEWED_A08_CATALOG_SCOPE, validateAttempt,
  validateCommit, validateManifest, validatePreview } from "../release/verify-internal-release-update.mjs";
import { validateOriginalCompletion } from "../release/continue-committed-internal-release.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const hash = (value) => createHash("sha256").update(Buffer.isBuffer(value) ? value : JSON.stringify(value)).digest("hex");
const need = (value, code) => { if (!value) throw new Error(`t9_late.${code}`); };
const same = (a, b) => typeof a === "string" && typeof b === "string" && pathKey(a) === pathKey(b);
const inside = (root, path) => { const part = relative(root, path); return part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`); };
const zero = (value) => value?.code === 0 && value.signal === null;
export const T9 = Object.freeze({
  original: ".validation/t9/outputs/06-upgrade/receipt.json",
  original_sha256: "d538045dd923074d5e8a170c82f16fa375b1ed35fb51ea91a2aad891d4fabfb0",
  source_build: "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
  source_manifest: "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea",
  target_build: "609bf054ae91d799f048c96edb78997b274c626cc189da6fb08bc9621471cb1f",
  target_manifest: "531bc49154c847812eee02c78fec36dbf3b43bc259d98475b8d3795e943eeb45",
  installer_sha256: "8464b4c8eb164bd17f21ea6986998b3a2dc69ff3cff3a73c4368ffd8ca1d81f1",
  session_id: "35c53dc2b832d5a74b888136ea00f1314e04016ea3d4faa6df22f4c72108c11a",
  installer_pid: 53340,
  person_id: "10744190a937f6e5ac8068efdc757299b33a203b3b7fd3f3bb7a42e748865962",
  device_id: "b7032990e604b980ddbd86ce4193463c",
});
export const T9_PROCESS = Object.freeze({ pid: 38048, creation_ticks_utc: "639294072181629117",
  executable: join(ROOT, ".validation/base4/installed-baseline/releases", T9.target_build, "yichen.exe") });

export function validateT9Original(original, workspace = ROOT) {
  const root = dirname(resolve(workspace, T9.original));
  need(original?.schema_version === 1 && original.kind === "internal_release_same_schema_update"
    && original.status === "HOLD_failed_or_unknown_no_replay" && original.stage === "original_commit_observation_started"
    && equal(original.failure, { code: "internal_update.observation_unknown" }) && original.commit == null
    && original.owner_readback?.after == null && original.installed_cpu_speech == null, "original_hold_changed");
  need(original.seals?.baseline_build === T9.source_build && original.seals.baseline_manifest_sha256 === T9.source_manifest
    && original.seals.candidate_build === T9.target_build && original.seals.candidate_manifest_sha256 === T9.target_manifest
    && original.seals.installer_sha256 === T9.installer_sha256 && original.attempt?.session_id === T9.session_id
    && original.persistent_catalog?.transition_scope === REVIEWED_A08_CATALOG_SCOPE
    && original.persistent_catalog.source_target_equal === false, "original_seals_changed");
  need(original.counters?.original_update_attempts === 1 && original.counters.business_retries === 0
    && original.counters.model_calls_issued === 0 && original.synthetic_identity?.person_id === T9.person_id
    && original.synthetic_identity.device_id === T9.device_id && original.synthetic_identity.password_persisted === false
    && zero(original.baseline_natural_exit) && equal(original.baseline_exit_acknowledgement, { kind: "acknowledged", accepted: true })
    && original.baseline_output_completion?.complete === true, "original_execution_changed");
  const paths = { installation: resolve(workspace, ".validation/base4/installed-baseline"),
    data: resolve(workspace, ".validation/base4/installed-baseline/data"), backup: join(root, "backup") };
  need(same(original.installation, paths.installation) && same(original.data, paths.data)
    && same(original.backup_root, paths.backup) && same(original.evidence, root), "original_paths_changed");
  return { root, paths, expected: { baselineBuildId: T9.source_build, baselineManifestSha256: T9.source_manifest,
    buildId: T9.target_build, manifestSha256: T9.target_manifest, installerSha256: T9.installer_sha256,
    ownerCatalogTransition: REVIEWED_A08_CATALOG_SCOPE } };
}

export function validateT9Before(original, before, responses, nativeBefore, nativeIntents, conversationIntents) {
  need(equal(original.owner_readback.before, before) && before?.status === "passed" && before.phase === "before_upgrade"
    && before.auth_mode === "normal" && before.state === "seed_completed" && before.conversation?.acknowledged === true
    && before.conversation.local_provider_calls === 8 && before.conversation.real_provider_calls === 0,
  "original_before_receipt_changed");
  const owner = nativeBefore?.identity;
  need(responses?.kind === "original_synthetic_owner_responses" && responses.phase === "before" && responses.version === 1
    && nativeBefore?.kind === "native_persistent_owner_readback" && nativeBefore.phase === "seed_readback" && nativeBefore.status === "passed"
    && owner?.person_id === T9.person_id && owner.device_id === T9.device_id && owner.build_id === T9.source_build
    && equal(owner, before.native_persistent_owners?.normal_identity)
    && hash(responses.responses?.native_source_projection) === before.memory?.projection_sha256
    && hash(responses.responses?.saved_user_configuration) === before.saved_user_configuration?.snapshot_sha256,
  "original_before_payload_changed");
  need(Array.isArray(nativeIntents) && nativeIntents.length > 0 && Array.isArray(conversationIntents)
    && conversationIntents.length > 0 && conversationIntents.every((row) => row.phase === "seed")
    && conversationIntents.at(-1).stage === "acknowledged"
    && conversationIntents.at(-1).request_id === before.conversation.request_id,
  "after_attempt_or_original_intents_changed");
}

export function validateT9Terminal(original, bundle, workspace = ROOT) {
  const { paths, expected } = validateT9Original(original, workspace);
  validatePreview(bundle.preview, paths, expected);
  const journalPath = validateAttempt(bundle.locator, paths, expected);
  need(equal(bundle.preview, original.preview) && equal(bundle.locator, original.attempt), "original_transaction_intents_changed");
  validateCommit(bundle.completion, bundle.journal, bundle.descriptor, bundle.preview, bundle.locator, paths, expected);
  need(bundle.completion.session_id === T9.session_id && bundle.journal.inventory_sha256 === bundle.inventory_sha256,
    "original_inventory_binding_changed");
  const exit = validateOriginalCompletion(bundle.exit, original, "process-exit");
  const output = validateOriginalCompletion(bundle.output, original, "output-completion");
  const diagnostic = bundle.diagnostic;
  need(bundle.exit.pid === T9.installer_pid && diagnostic?.kind === "original_installer_process_observation"
    && diagnostic.event === "installer-diagnostic-observation" && diagnostic.pid === T9.installer_pid
    && same(diagnostic.executable, original.input_installer) && diagnostic.business_verdict_changed === false
    && diagnostic.facts?.status === "observed" && diagnostic.facts.pid === T9.installer_pid
    && zero(diagnostic.facts.natural_exit) && diagnostic.facts.diagnostic?.complete === true
    && diagnostic.facts.diagnostic.pid === T9.installer_pid && diagnostic.facts.diagnostic.business_exit === 0,
  "original_diagnostic_unproved");
  return { journalPath, original_installer_natural_exit: exit, installer_output_completion: output };
}

async function metadata(path, validation, references, name, { limit = 64 * 1024 * 1024, lines = false } = {}) {
  path = resolve(path);
  need(inside(validation, path), "metadata_outside_validation");
  for (let parent = path; ; parent = dirname(parent)) {
    const info = await lstat(parent);
    need(!info.isSymbolicLink() && same(await realpath(parent), parent)
      && (parent === path ? info.isFile() && info.nlink === 1 : info.isDirectory()), "ordinary_metadata_required");
    if (same(parent, validation)) break;
    need(inside(validation, parent), "metadata_chain_escaped");
  }
  const before = await lstat(path, { bigint: true });
  need(before.size > 0n && before.size <= BigInt(limit), "metadata_size_invalid");
  const bytes = await readFile(path), after = await lstat(path, { bigint: true });
  need(before.size === after.size && before.mtimeNs === after.mtimeNs && before.ino === after.ino && bytes.length <= limit,
    "metadata_changed_during_read");
  references[name] = { path, sha256: hash(bytes), size_bytes: bytes.length };
  const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes).replace(/^\uFEFF/, "");
  return lines ? text.trim().split(/\r?\n/).filter(Boolean).map(JSON.parse) : JSON.parse(text);
}

export async function collectT9LateTerminal({ workspace = ROOT } = {}) {
  workspace = resolve(workspace);
  const validation = join(workspace, ".validation"), references = {}, originalPath = resolve(workspace, T9.original);
  const load = (path, name, options) => metadata(path, validation, references, name, options);
  const original = await load(originalPath, "original_hold");
  need(references.original_hold.sha256 === T9.original_sha256, "original_receipt_pin_changed");
  const { root, paths, expected } = validateT9Original(original, workspace);
  const before = await load(join(root, "owner-readback-before.json"), "before_receipt");
  need(same(before.owner_response_artifact, join(root, "owner-readback-before-owner-responses.json"))
    && same(before.native_owner_response_artifact, join(root, "native-persistent-owners-before.json"))
    && same(before.native_owner_intents_artifact, join(root, "native-persistent-owner-intents.jsonl")), "before_artifact_path_changed");
  const responses = await load(before.owner_response_artifact, "before_public_payload");
  const nativeBefore = await load(before.native_owner_response_artifact, "before_native_payload");
  const intents = await load(before.native_owner_intents_artifact, "before_native_intents", { lines: true });
  const conversations = await load(join(root, "owner-conversation-intents.jsonl"), "original_conversation_intents", { lines: true });
  validateT9Before(original, before, responses, nativeBefore, intents, conversations);
  const preview = await load(join(paths.backup, "installer-preview.json"), "original_preview");
  const locator = await load(join(paths.backup, "installer-result.started.json"), "original_locator");
  const journalPath = validateAttempt(locator, paths, expected);
  const bundle = { preview, locator, completion: await load(join(paths.backup, "installer-result.json"), "original_completion"),
    journal: await load(journalPath, "original_journal"), descriptor: await load(join(paths.installation, "active-release.json"), "active_descriptor"),
    exit: await load(join(root, "actual-a02-exe-update.process-exit.json"), "original_exit"),
    output: await load(join(root, "actual-a02-exe-update.output-completion.json"), "original_eof"),
    diagnostic: await load(join(root, "actual-a02-exe-update.installer-diagnostic-observation.json"), "original_diagnostic") };
  const inventory = await load(join(dirname(journalPath), "backup-inventory.json"), "backup_inventory", { limit: 128 * 1024 * 1024 });
  bundle.inventory_sha256 = references.backup_inventory.sha256;
  const terminal = validateT9Terminal(original, bundle, workspace);
  const source = await load(join(dirname(journalPath), "old-program/yichen-release-manifest.json"), "source_manifest");
  const target = await load(join(paths.installation, "releases", T9.target_build, "yichen-release-manifest.json"), "target_manifest");
  need(references.source_manifest.sha256 === T9.source_manifest && references.target_manifest.sha256 === T9.target_manifest, "manifest_pin_changed");
  validateManifest(source, T9.source_build, null, { verifiedManifestSha256: T9.source_manifest });
  validateManifest(target, T9.target_build, T9.source_build, { verifiedManifestSha256: T9.target_manifest });
  need(classifyOwnerCatalogTransition(source.maintenance.persistent_owner_catalog, target.maintenance.persistent_owner_catalog,
    { sourceBuildId: T9.source_build, sourceManifestSha256: T9.source_manifest }) === REVIEWED_A08_CATALOG_SCOPE, "catalog_transition_changed");
  need(Array.isArray(inventory.program) && inventory.program.length > 0 && Array.isArray(inventory.data) && inventory.data.length > 0,
    "original_backup_inventory_invalid");
  const coldExit = Date.parse(original.baseline_output_completion.child_close.observed_at);
  const exitAt = Date.parse(bundle.exit.observed_at_utc);
  need(Number.isFinite(coldExit) && Number.isFinite(exitAt) && exitAt > coldExit, "original_timing_unproved");
  return { schema_version: 1, kind: "t9_original_late_terminal_metadata_settlement",
    status: "terminal_metadata_verified_acceptance_incomplete", original_hold_unchanged: true, input_evidence: references,
    session_id: T9.session_id, seals: original.seals, installation: paths.installation, data: paths.data,
    original_identity: { person_id: T9.person_id, device_id: T9.device_id }, original_before_payload_bound: true,
    commit: bundle.completion, program_only_validation: bundle.journal.program_only_validation,
    original_installer_natural_exit: terminal.original_installer_natural_exit, installer_output_completion: terminal.installer_output_completion,
    backup: { inventory_sha256: bundle.inventory_sha256, program_files: inventory.program.length, data_files: inventory.data.length,
      product_reported_cold_data_snapshot_unchanged: true, independent_backup_byte_verification_performed: false },
    timing: { original_hold_at_utc: original.completed_at_utc, original_installer_exit_at_utc: bundle.exit.observed_at_utc,
      post_cold_to_installer_exit_ms: exitAt - coldExit, after_hold_exit_ms: exitAt - Date.parse(original.completed_at_utc) },
    owner_after: { status: "not_performed", same_original_identity_authentication_required: true },
    installed_cpu_speech: { status: "not_performed" },
    counters: { installer_starts: 0, app_starts: 0, identity_creates: 0, identity_logins: 0, native_calls: 0,
      seed_replays: 0, model_calls: 0, cpu_calls: 0, normal_exit_dispatches: 0, program_or_data_member_hashes: 0 },
    limits: ["Original HOLD is not replaced or relabeled passed.", "Journal/metadata are not authenticated owner-after or CPU acceptance.",
      "No independent full backup byte/hash check was performed by this metadata-only collector.",
      "Normal authentication needs the original in-memory passphrase; an encrypted identity backup does not recover it."] };
}

export function validateLockedT9Auth(auth) {
  const identity = auth?.identities?.filter((row) => row.person_id === T9.person_id);
  need(auth?.phase === "locked" && auth.identity_count === 1 && auth.identities?.length === 1 && identity?.length === 1
    && auth.default_identity?.person_id === T9.person_id
    && same(identity[0].package_path, join(ROOT, ".validation/base4/installed-baseline/data/identities", T9.person_id, "formal.yid")),
  "locked_original_identity_changed");
  return { phase: "locked", identity_count: 1, person_id: T9.person_id, package_path: identity[0].package_path,
    authenticated_device_continuity_claimed: false };
}

export async function dispatchLockedT9Exit(peer, auth, report, evidence, { nativeApi, claim } = {}) {
  const locked = validateLockedT9Auth(auth);
  need(report.normal_exit_attempted !== true && peer.exitRequested === false, "normal_exit_already_attempted_no_replay");
  await claim();
  report.normal_exit_attempted = true;
  report.auth_observation = locked;
  await nativeApi.normalExit(peer, evidence, "t9-locked-original", T9_PROCESS, async () => { report.normal_exit_dispatches = 1; });
  need(report.natural_exit?.status === "exited" && report.natural_exit.natural_exit_code === 0 && report.natural_exit.timed_out === false
    && equal(report.exit_acknowledgement, { kind: "acknowledged", accepted: true }), "original_normal_exit_unproved");
}

async function closeLockedOriginal() {
  const root = join(ROOT, ".validation/u9"), references = {};
  const settlement = await metadata(join(root, "receipt.json"), join(ROOT, ".validation"), references, "late_settlement");
  need(settlement.kind === "t9_original_late_terminal_metadata_settlement"
    && settlement.status === "terminal_metadata_verified_acceptance_incomplete" && settlement.session_id === T9.session_id
    && settlement.original_hold_unchanged === true && settlement.input_evidence?.original_hold?.sha256 === T9.original_sha256
    && settlement.owner_after?.status === "not_performed" && settlement.installed_cpu_speech?.status === "not_performed",
  "metadata_settlement_first_required");
  await metadata(resolve(ROOT, T9.original), join(ROOT, ".validation"), references, "original_hold");
  need(references.original_hold.sha256 === T9.original_sha256, "original_receipt_pin_changed");
  const report = { schema_version: 1, kind: "t9_original_locked_app_normal_exit", status: "HOLD_failed_or_unknown_no_replay",
    original_hold: references.original_hold, late_settlement: references.late_settlement, original_hold_unchanged: true,
    target_process: T9_PROCESS, auth_observation: null, commands: [], normal_exit_dispatches: 0,
    identity_logins: 0, business_writes: 0, cpu_calls: 0, owner_after_performed: false, app_starts: 0 };
  const nativeApi = await import("./native-session.mjs");
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ??= "C:/Users/23170/.cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright";
  let peer;
  try {
    peer = await nativeApi.connectNative(14515, report, null, "http://tauri.localhost/");
    const auth = await nativeApi.invoke(peer, "identity_auth_status", "identity.auth_status", {});
    await dispatchLockedT9Exit(peer, auth, report, root, { nativeApi,
      claim: () => writeFile(join(root, "normal-exit-attempt.claim.json"), JSON.stringify({
        kind: "one_exact_original_locked_app_normal_exit_attempt", session_id: T9.session_id,
        target_process: T9_PROCESS, original_hold_sha256: T9.original_sha256, automatic_reclaim_permitted: false }, null, 2) + "\n", { flag: "wx" }) });
    report.status = "passed";
  } catch (error) { report.failure = { code: /^t9_late\.[a-z_]+$/.test(error.message) ? error.message : "t9_late.normal_exit_unknown_no_replay" }; }
  finally { if (peer?.browser.isConnected()) await peer.browser.close(); }
  await writeFile(join(root, "exit-receipt.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  console.log(JSON.stringify({ status: report.status, evidence: join(root, "exit-receipt.json"), normal_exit_dispatches: report.normal_exit_dispatches }));
  if (report.status !== "passed") process.exitCode = 1;
}

async function main(args) {
  if (args.length === 1 && args[0] === "--normal-exit-locked-original") return closeLockedOriginal();
  need(args.length === 1 && args[0] === "--metadata-only", "metadata_only_flag_required");
  const report = await collectT9LateTerminal();
  const root = join(ROOT, ".validation/u9");
  await mkdir(root, { recursive: true });
  const destination = join(root, "receipt.json");
  await writeFile(destination, JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  console.log(JSON.stringify({ status: report.status, evidence: destination, owner_after: report.owner_after.status, cpu: report.installed_cpu_speech.status }));
}

if (process.argv[1] && same(process.argv[1], fileURLToPath(import.meta.url)))
  main(process.argv.slice(2)).catch((error) => { console.error(JSON.stringify({ code: /^t9_late\.[a-z_]+$/.test(error.message)
    ? error.message : "t9_late.metadata_unproved" })); process.exitCode = 1; });
