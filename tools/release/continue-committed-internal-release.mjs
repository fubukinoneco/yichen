import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import * as native from "../verify/native-session.mjs";
import * as owners from "../verify/internal-release-owner-readback.mjs";
import { validatePreview, validateAttempt, validateCommit, pathKey, safeFailure } from "./verify-internal-release-update.mjs";

const HEX = /^[a-f0-9]{64}$/;
const need = (value, code) => { if (!value) throw new Error(`committed_supplement.${code}`); };
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const samePath = (a, b) => typeof a === "string" && typeof b === "string" && pathKey(a) === pathKey(b);
const inside = (root, path) => { const value = relative(root, path); return value && !isAbsolute(value) && value !== ".." && !value.startsWith(`..${sep}`); };
const READONLY_COMMANDS = new Set(["identity.auth_status", "desktop.version_maintenance", "beichen.frontend_embed_info",
  "llm.management.providers.snapshot", "notebook.inspect", "notebook.get", "notebook.operation_get", "notebook.templates_list",
  "notebook.checkpoint_get", "multimedia.playlists.load", "component.instance_list", "component.user_data.read", "component.user_data.list",
  "xingshi.formal.business.query", "xingshi.formal.business.get"]);

export function assertReadonlyNativeCommand(command) {
  need(READONLY_COMMANDS.has(command), "unapproved_native_mutation_forbidden");
}

export function parseArguments(args) {
  const values = new Map(), flags = ["--execute-reviewed-continuation", "--with-installed-cpu-speech", "--normal-exit-after-readback"];
  const parameters = ["--original-receipt", "--expected-original-sha256", "--evidence-root", "--debug-port"];
  for (let index = 0; index < args.length; index++) {
    const name = args[index];
    need([...parameters, ...flags].includes(name) && !values.has(name), "unknown_or_duplicate_argument");
    const value = flags.includes(name) ? true : args[++index];
    need(value === true || typeof value === "string" && !value.startsWith("--"), "missing_argument_value");
    values.set(name, value);
  }
  need([...parameters, ...flags].every((name) => values.has(name)) && HEX.test(values.get("--expected-original-sha256")), "explicit_authorization_required");
  const port = Number(values.get("--debug-port"));
  need(Number.isSafeInteger(port) && port > 0 && port < 65536, "debug_port_invalid");
  return { originalReceipt: values.get("--original-receipt"), originalSha256: values.get("--expected-original-sha256"),
    evidenceRoot: values.get("--evidence-root"), port };
}

async function plain(path, directory = false) {
  path = resolve(path);
  for (let item = path; ; item = dirname(item)) {
    const info = await lstat(item);
    need(!info.isSymbolicLink() && (item !== path || directory ? info.isDirectory() : info.isFile() && info.nlink === 1), "ordinary_path_required");
    need(samePath(await realpath(item), item), "redirected_path_rejected");
    if (dirname(item) === item) break;
  }
  return path;
}

async function evidenceFile(path, root, { json = true, limit = 32 * 1024 * 1024 } = {}) {
  need(inside(root, resolve(path)), "file_outside_owned_root");
  path = await plain(path);
  const before = await lstat(path, { bigint: true });
  need(before.size <= BigInt(limit), "evidence_unbounded");
  const bytes = await readFile(path), after = await lstat(path, { bigint: true });
  need(bytes.length <= limit && before.size === after.size && before.mtimeNs === after.mtimeNs && before.ino === after.ino,
    "evidence_changed_during_read");
  return { reference: { path, sha256: hash(bytes) }, value: json ? JSON.parse(bytes.toString("utf8").replace(/^\uFEFF/, "")) : bytes };
}

const zeroExit = (value) => value?.code === 0 && value.signal === null;

export function validateCommittedOriginal(original, failure, before, nativeBefore, intents) {
  need(original?.kind === "internal_release_same_schema_update" && original.status === "HOLD_failed_or_unknown_no_replay"
    && original.stage === "probe_login_and_readback_attempted" && original.failure?.code === "internal_update.owner_hook_failed"
    && original.failure.owner_code === "owner_readback.after_failed_no_replay", "original_hold_not_eligible");
  need(original.counters?.original_update_attempts === 1 && original.counters.business_retries === 0
    && original.counters.model_calls_issued === 0 && original.commit?.outcome === "committed"
    && original.commit.phase === "activated_without_data_migration" && original.transaction_proof?.data_snapshot_unchanged === true
    && zeroExit(original.baseline_natural_exit) && original.baseline_output_completion?.complete === true,
  "original_committed_transaction_required");
  need(failure?.state === "held_no_replay" && failure.provider_closed === true && failure.provider_failure_code === null
    && failure.http_failure === null && isDeepStrictEqual(failure.owner_evidence?.readback, {})
    && failure.local_provider_audit?.length === 8 && failure.local_provider_audit.every((row, index) => row.phase === "seed" && row.step === index)
    && !intents.some((row) => row.phase === "readback"), "original_after_write_or_unknown_rejected");
  need(before?.status === "passed" && before.auth_mode === "normal" && before.phase === "before_upgrade"
    && isDeepStrictEqual(before, original.owner_readback?.before)
    && nativeBefore?.status === "passed" && nativeBefore.identity?.build_id === original.seals?.baseline_build
    && isDeepStrictEqual(nativeBefore.identity, before.native_persistent_owners?.normal_identity), "original_before_binding_changed");
  need(original.native_readback?.same_person === true && original.native_readback.same_device === true
    && original.native_readback.device_created === false && original.native_readback.build_id === original.seals.candidate_build
    && samePath(original.native_readback.data_root, original.data)
    && original.updated_process?.pid > 0 && /^[0-9]+$/.test(original.updated_process.creation_ticks_utc ?? "")
    && samePath(original.updated_process.executable, join(original.native_readback.program_root, "yichen.exe")),
  "original_target_login_unproven");
}

export function committedBeforeRoleStorage(original, owner, inventory, reference) {
  const session = join(original.backup_root, `yichen-upgrade-${original.commit.session_id}`);
  need(samePath(reference?.path, join(session, "backup-inventory.json")) && HEX.test(reference?.sha256 ?? "")
    && reference.sha256 === original.transaction_proof?.inventory_sha256, "original_role_inventory_binding_changed");
  need(owner?.build_id === original.seals?.baseline_build && HEX.test(owner.person_id ?? "")
    && /^[a-f0-9]{32}$/.test(owner.device_id ?? ""), "original_role_owner_binding_changed");
  const safeMember = (value) => typeof value === "string" && value.length > 0 && !value.includes("\\")
    && !value.includes(":") && value.split("/").every((part) => part.length > 0 && part !== "." && part !== "..");
  need(Array.isArray(inventory?.data) && Array.isArray(inventory.data_directories)
    && inventory.data.length === original.backup_readback?.["old-data"]?.files
    && inventory.data_directories.length === original.backup_readback?.["old-data"]?.directories
    && inventory.data.every((row) => safeMember(row.path) && HEX.test(row.sha256 ?? "")
      && Number.isSafeInteger(row.size_bytes) && row.size_bytes >= 0)
    && inventory.data_directories.every(safeMember), "original_role_inventory_invalid");
  const relativePath = `sidecars/beichen/${owner.person_id}/runtime_state/beichen_hub/native_frontend.json`;
  need(!inventory.data_directories.some((path) => path.toLowerCase() === relativePath), "original_role_storage_type_invalid");
  return { absent: !inventory.data.some((row) => row.path.toLowerCase() === relativePath), path: join(original.data, relativePath),
    person_id: owner.person_id, device_id: owner.device_id, build_id: owner.build_id,
    source: "original_committed_backup_inventory", inventory: structuredClone(reference) };
}

export function retainedTransactionExpected(original) {
  const seals = original?.seals;
  need(seals && ["baseline_build", "baseline_manifest_sha256", "candidate_build", "candidate_manifest_sha256", "installer_sha256"]
    .every((name) => HEX.test(seals[name] ?? "")) && HEX.test(original.commit?.session_id ?? ""), "original_seals_incomplete");
  return { baselineBuildId: seals.baseline_build, baselineManifestSha256: seals.baseline_manifest_sha256,
    buildId: seals.candidate_build, manifestSha256: seals.candidate_manifest_sha256, installerSha256: seals.installer_sha256,
    sourceActivation: original.preview.activation, ownerCatalogTransition: original.persistent_catalog.transition_scope };
}

export function validateRetainedTransactionMetadata(original, { plan, locator, completion, journal, descriptor }, paths) {
  const expected = retainedTransactionExpected(original);
  validatePreview(plan, paths, expected);
  const journalPath = validateAttempt(locator, paths, expected);
  validateCommit(completion, journal, descriptor, plan, locator, paths, expected);
  need(isDeepStrictEqual(completion, original.commit) && isDeepStrictEqual(plan, original.preview)
    && isDeepStrictEqual(locator, original.attempt)
    && journal.inventory_sha256 === original.transaction_proof.inventory_sha256
    && journal.phase === original.transaction_proof.phase && completion.session_id === original.transaction_proof.session_id,
  "original_commit_changed");
  return { expected, journalPath };
}

export function validateOriginalCompletion(observation, original, event) {
  const children = original.processes.filter((row) => samePath(row.executable, original.input_installer)), child = children[0];
  need(children.length === 1 && (!child.exit || zeroExit(child.exit)) && observation?.kind === "original_installer_process_observation"
    && observation.event === event && observation.pid === child.pid && samePath(observation.executable, original.input_installer)
    && observation.business_verdict_changed === false, "original_installer_observation_mismatch");
  const facts = observation.facts;
  if (event === "process-exit") need(zeroExit(facts), "original_installer_exit_unproven");
  else need(facts?.complete === true && facts.timed_out === false && isDeepStrictEqual(facts.missing_facts, [])
    && zeroExit(facts.child_exit) && zeroExit(facts.child_close)
    && ["stdout", "stderr"].every((name) => ["readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"]
      .every((key) => facts[name]?.[key] === true) && facts[name].readable_error === null && facts[name].writer_error === null),
  "original_installer_eof_incomplete");
  return facts;
}

export async function claimCommittedContinuation(workspace, binding, evidenceRoot) {
  workspace = resolve(workspace);
  need(/^i:\\/i.test(workspace) && HEX.test(binding?.session_id ?? "")
    && inside(join(workspace, ".validation"), resolve(evidenceRoot)), "continuation_claim_scope_invalid");
  const directory = await plain(join(workspace, ".validation"), true);
  const path = join(directory, `committed-acceptance-${binding.session_id}.claim.json`);
  const value = { schema_version: 1, kind: "one_committed_acceptance_attempt_claim_not_result",
    original_binding: binding, supplement_root: resolve(evidenceRoot), automatic_reclaim_permitted: false };
  const bytes = JSON.stringify(value, null, 2) + "\n";
  try { await writeFile(path, bytes, { flag: "wx", flush: true }); }
  catch (error) {
    throw new Error(error.code === "EEXIST" ? "committed_supplement.continuation_already_claimed_no_replay"
      : "committed_supplement.continuation_claim_create_failed");
  }
  return { path, sha256: hash(bytes) };
}

export async function completeRemainingOwnerChecks(context, baseline, { ownerApi = owners, persist = async () => {},
  claim = () => claimCommittedContinuation(context.paths.workspace, context.committedContinuation, context.paths.root) } = {}) {
  const report = context.report;
  report.stage = "readonly_preservation"; await persist();
  const preserved = await ownerApi.readCommittedOwnerPreservation(context, baseline);
  report.readonly_preservation = preserved.proof; await persist();
  report.continuation_claim = await claim(); await persist();
  report.stage = "independent_new_readback"; await persist();
  const after = await ownerApi.runIndependentCommittedOwnerReadback(context, baseline, preserved);
  report.owner_readback = { ...report.owner_readback, after };
  report.stage = "installed_cpu_speech"; await persist();
  await ownerApi.runOptionalInstalledCpuSpeech(context, after, { env: { ...process.env, [ownerApi.INSTALLED_CPU_SPEECH_ENV]: "1" } });
  return after;
}

export async function execute(workspace, expected, { nativeApi = native, ownerApi = owners } = {}) {
  workspace = resolve(workspace);
  const validation = join(workspace, ".validation"), originalPath = resolve(workspace, expected.originalReceipt);
  const root = resolve(workspace, expected.evidenceRoot);
  need(/^i:\\/i.test(workspace) && inside(validation, originalPath) && inside(validation, root)
    && !inside(dirname(originalPath), root) && root !== dirname(originalPath), "independent_i_drive_evidence_required");
  await plain(dirname(root), true);
  await mkdir(root);
  const report = { schema_version: 1, kind: "internal_release_committed_acceptance_supplement", status: "HOLD_failed_or_unknown_no_replay",
    started_at_utc: new Date().toISOString(), original_hold_unchanged: true, commands: [], owner_http_commands: [],
    counters: { installer_starts: 0, identity_creates: 0, seed_replays: 0, business_retries: 0, new_readback_tasks: 0 },
    scope: "Original committed transaction plus independent later verification; never a corrected original pass." };
  let context, peer;
  const persist = () => writeFile(join(root, "session-progress.json"), JSON.stringify(report, null, 2) + "\n");
  try {
    const original = await evidenceFile(originalPath, validation);
    need(original.reference.sha256 === expected.originalSha256, "original_receipt_sha256_mismatch");
    const old = original.value, oldRoot = dirname(originalPath), references = { original_receipt: original.reference };
    const load = async (name, file, options) => { const result = await evidenceFile(file, validation, options); references[name] = result.reference; return result.value; };
    const before = await load("before_receipt", join(oldRoot, "owner-readback-before.json"));
    const beforeResponses = await load("before_owner_responses", before.owner_response_artifact);
    const nativeBefore = await load("before_native_responses", before.native_owner_response_artifact);
    const failure = await load("after_failure", join(oldRoot, "owner-readback-after-failed.json"));
    const conversationBytes = await load("original_conversation_intents", join(oldRoot, "owner-conversation-intents.jsonl"), { json: false });
    const conversationIntents = conversationBytes.toString("utf8").trim().split(/\r?\n/).filter(Boolean).map(JSON.parse);
    const nativeIntents = await load("original_native_intents", before.native_owner_intents_artifact, { json: false });
    validateCommittedOriginal(old, failure, before, nativeBefore, conversationIntents);
    need(beforeResponses.kind === "original_synthetic_owner_responses" && beforeResponses.version === 1
      && beforeResponses.phase === "before", "before_responses_invalid");
    const paths = { workspace, root, installation: resolve(old.installation), data: resolve(old.data),
      fixtureRoot: dirname(resolve(old.installation)), candidate: resolve(old.candidate), backup: resolve(old.backup_root) };
    need(inside(validation, paths.installation) && samePath(paths.data, join(paths.installation, "data"))
      && inside(join(workspace, "build"), paths.candidate)
      && samePath(paths.backup, join(oldRoot, "backup")), "original_paths_invalid");
    await plain(paths.data, true);
    await plain(join(paths.data, "system/agent-bridge/endpoint.json"));
    for (const path of [join(paths.installation, "active-release.next.json"), join(paths.data, "system/maintenance-pending.json")]) {
      try { await lstat(path); throw new Error("committed_supplement.another_maintenance_transaction_present"); }
      catch (error) { if (error.code !== "ENOENT") throw error; }
    }
    retainedTransactionExpected(old);
    const plan = await load("original_preview", join(paths.backup, "installer-preview.json"));
    const locator = await load("original_locator", join(paths.backup, "installer-result.started.json"));
    const journalPath = join(paths.backup, `yichen-upgrade-${old.commit.session_id}`, "maintenance-journal.json");
    const completion = await load("original_commit", join(paths.backup, "installer-result.json"));
    const journal = await load("original_journal", journalPath);
    const descriptor = await load("original_active_descriptor", join(paths.installation, "active-release.json"));
    validateRetainedTransactionMetadata(old, { plan, locator, completion, journal, descriptor }, paths);
    const inventory = await load("original_backup_inventory", join(dirname(journalPath), "backup-inventory.json"));
    const beforeRoleStorage = committedBeforeRoleStorage(old, nativeBefore.identity, inventory, references.original_backup_inventory);
    const selectedManifest = await load("selected_manifest", join(old.native_readback.program_root, "yichen-release-manifest.json"));
    need(references.selected_manifest.sha256 === old.seals.candidate_manifest_sha256
      && selectedManifest.build_id === old.seals.candidate_build, "selected_manifest_changed");
    const processExit = await load("original_installer_exit", join(oldRoot, "actual-a02-exe-update.process-exit.json"));
    report.original_installer_natural_exit = validateOriginalCompletion(processExit, old, "process-exit");
    const diagnostic = await load("original_installer_diagnostic", join(oldRoot, "actual-a02-exe-update.installer-diagnostic-observation.json"));
    need(diagnostic.pid === processExit.pid && diagnostic.facts?.status === "observed"
      && zeroExit(diagnostic.facts.natural_exit) && diagnostic.facts.diagnostic?.complete === true
      && diagnostic.facts.diagnostic.business_exit === 0, "original_installer_diagnostic_unproved");
    await load("original_installer_diagnostic_log", join(oldRoot, "actual-a02-exe-update.installer-diagnostic.ini"), { json: false, limit: 131072 });
    const binding = { validated: true, original_receipt: original.reference, source_build_id: old.seals.baseline_build,
      source_manifest_sha256: old.seals.baseline_manifest_sha256, candidate_build_id: old.seals.candidate_build,
      candidate_manifest_sha256: old.seals.candidate_manifest_sha256, inventory_sha256: journal.inventory_sha256,
      installer_sha256: old.seals.installer_sha256,
      session_id: completion.session_id, target_process: old.updated_process, data_root: paths.data };
    report.original_binding = binding; report.input_evidence = references; report.seals = structuredClone(old.seals);
    report.owner_readback = { before }; report.updated_process = structuredClone(old.updated_process);
    const target = await nativeApi.findOwnedProcess(old.updated_process.executable);
    need(isDeepStrictEqual(target, old.updated_process), "original_target_process_not_live");
    peer = await nativeApi.connectNative(expected.port, report);
    const identity = { person_id: nativeBefore.identity.person_id, device_id: nativeBefore.identity.device_id };
    context = { paths, identity, native: nativeApi, report, committedContinuation: binding, committedBeforeRoleStorage: beforeRoleStorage,
      continuationPhase: "readonly_preservation", originalNativeIntentsArtifact: before.native_owner_intents_artifact,
      call: async (name, command, payload) => {
        assertReadonlyNativeCommand(command);
        return nativeApi.invoke(peer, name, command, payload);
      } };
    const baseline = ownerApi.restoredCommittedOwnerBaseline(before, beforeResponses.responses, nativeBefore,
      nativeIntents.toString("utf8").trim().split(/\r?\n/).filter(Boolean).map(JSON.parse), await ownerApi.loadNativeOwnerModels());
    await completeRemainingOwnerChecks(context, baseline, { ownerApi, persist });
    report.stage = "normal_target_exit"; await persist();
    await nativeApi.normalExit(peer, root, "supplement-updated-app", target);
    report.probe_natural_exit = report.natural_exit; report.probe_exit_acknowledgement = report.exit_acknowledgement;
    need(report.probe_exit_acknowledgement?.kind === "acknowledged" && report.probe_exit_acknowledgement.accepted === true,
      "target_exit_ack_unproven");
    peer = null;
    report.cdp_disconnected = true;
    const outputPath = join(oldRoot, "actual-a02-exe-update.output-completion.json"), deadline = Date.now() + 30_000;
    let output;
    while (Date.now() < deadline) {
      try { output = await load("original_installer_output", outputPath); break; }
      catch (error) {
        if (!(error.code === "ENOENT" || error instanceof SyntaxError
          || error.message === "committed_supplement.evidence_changed_during_read")) throw error;
      }
      await new Promise((done) => setTimeout(done, 250));
    }
    need(output !== undefined, "original_installer_eof_observation_unavailable");
    report.installer_output_completion = validateOriginalCompletion(output, old, "output-completion");
    report.original_hold_unchanged = (await evidenceFile(originalPath, validation)).reference.sha256 === expected.originalSha256;
    need(report.original_hold_unchanged, "original_hold_changed");
    report.status = "passed"; report.stage = "completed";
  } catch (error) {
    report.failure = /^committed_supplement\.[a-z_]+$/.test(error?.message ?? "") ? { code: error.message } : safeFailure(error);
  } finally {
    if (context) {
      report.verifier_resource_cleanup = await ownerApi.closeOwnedVerificationResources(context);
      if (!["closed", "not_bound"].includes(report.verifier_resource_cleanup.status)) {
        report.status = "HOLD_failed_or_unknown_no_replay"; report.cleanup_failure = "owned_provider_cleanup_unproven";
      }
    }
    if (peer?.browser) {
      try { await peer.browser.close(); report.cdp_disconnected = !peer.browser.isConnected(); }
      catch { report.cdp_disconnected = false; }
      if (!report.cdp_disconnected) { report.status = "HOLD_failed_or_unknown_no_replay"; report.cleanup_failure = "owned_cdp_cleanup_unproven"; }
    }
    report.completed_at_utc = new Date().toISOString();
    await writeFile(join(root, "receipt.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  }
  return report;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const expected = parseArguments(process.argv.slice(2));
  const report = await execute(fileURLToPath(new URL("../../", import.meta.url)), expected);
  console.log(JSON.stringify({ status: report.status, evidence: expected.evidenceRoot, failure: report.failure }));
  process.exitCode = report.status === "passed" ? 0 : 1;
}
