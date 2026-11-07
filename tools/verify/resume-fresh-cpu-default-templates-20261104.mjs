import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, readdir, realpath, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isDeepStrictEqual as equal } from "node:util";
import * as native from "./native-session.mjs";
import * as owners from "./internal-release-owner-readback.mjs";
import { requireHiddenMainWindow } from "./native-background-window-20261104.mjs";
import { claim, inspectFresh } from "../release/finish-internal-release-stages.mjs";

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
export const KNOWN = Object.freeze({ source: { path: join(ROOT, ".validation/cpu4/receipt.json"),
  sha256: "017fb466c66d8927126f33436d015771fd762431b416b4077b65f59bbfa1fb40" },
  evidence_root: join(ROOT, ".validation/cpu5"), claim: join(ROOT, ".validation/cpu4-default-templates-continuation.claim.json"),
  process: { pid: 95624, executable: join(ROOT, ".validation/tb04/outputs/05-fresh/installed-baseline/yichen.exe"), creation_ticks_utc: "639293888693900679" },
  debug_port: 1560, original_exec_session: 37777,
  identity: { person_id: "3ecdb6f716db08f365623d136ef384b0caf0c53f5131db176e7405af8ecb6979",
    device_id: "6db798cf6be5da106d9a64caf370a90c", workspace_id: "5a59ad0d56f1065cfbe39f31a8b82756" },
  target: { build_id: "4e6d5740632c34572a277a767e13bbb4eca693e94b5f4b29c7c48b136cb888bb",
    manifest_sha256: "78576994b7fbe1858b7b98ec43b68d8956c263593a05773114ed7b0052687ae9",
    installer_sha256: "693344e2a166a6f4f999402d7cd1454f9fcf45a88afd1e6cbbbb8345f43f37a8",
    worker_sha256: "94109491a8ea93f71021efa55b0e3493ad0609dc29b55f4eb8818843ad947532" } });
const hash = (value) => createHash("sha256").update(value).digest("hex");
const need = (condition, code) => { if (!condition) throw new Error(`cpu_continuation.${code}`); };
const key = native.pathKey;
const safeCode = (error) => /^(?:cpu_continuation|owner_readback|native_background)\.[a-z_]+$/.test(error?.message ?? "")
  ? error.message : "cpu_continuation.original_operation_failed_or_unknown";
async function plain(path, directory = false) {
  const info = await lstat(path);
  need(!info.isSymbolicLink() && (directory ? info.isDirectory() : info.isFile()) && key(await realpath(path)) === key(path), "ordinary_owned_path_required");
  return info;
}
async function pinned(reference) {
  const info = await plain(reference.path); need(info.size <= 4 * 1024 * 1024, "source_too_large");
  const bytes = await readFile(reference.path); need(bytes.length === info.size && hash(bytes) === reference.sha256, "source_pin_changed");
  return JSON.parse(bytes);
}
export function validateKnownSource(value, expected = KNOWN) {
  need(value?.kind === "internal_release_independent_fresh_cpu_acceptance" && value.status === "HOLD_failed_or_unknown_no_replay"
    && equal(value.failure, { code: "owner_readback.preexisting_enabled_model_channel_refused" }), "only_exact_known_precondition_refusal_allowed");
  need(equal(value.target, expected.target) && equal(value.application_process, expected.process) && value.debug_port === expected.debug_port
    && equal(value.registration?.identity, expected.identity), "original_identity_process_or_artifact_changed");
  need(equal(value.counters, { installer_starts: 0, app_starts: 1, identity_creates: 1, seed_replays: 0,
    model_chat_calls: 0, business_retries: 0, normal_exit_dispatches: 0 }), "prior_business_or_exit_attempt_refused");
  need(value.registration.initial_identity_count === 0 && value.registration.normal_formal_device === true
    && value.registration.device_created === true && value.registration.password_persisted === false
    && value.registration.backup_outside_data === true && value.registration.backup_bytes_equal === true,
  "original_normal_registration_evidence_required");
  need(equal(value.owner_http_commands, [
    { method: "GET", path: "/api/llm/channels", outcome: "succeeded", http_status: 200 },
    { method: "GET", path: "/api/settings", outcome: "succeeded", http_status: 200 }]), "prior_http_write_or_unknown_refused");
  const allowed = new Set(["identity.auth_status", "identity.create", "identity.confirm_backup", "desktop.version_maintenance", "beichen.frontend_embed_info"]);
  need(Array.isArray(value.commands) && value.commands.every((row) => allowed.has(row.command) && !row.late_result
    && (row.outcome === "succeeded" || row.command === "beichen.frontend_embed_info" && row.outcome === "rejected"
      && ["beichen.not_ready", "beichen.operation_busy"].includes(row.code)))
    && value.commands.filter((row) => row.command === "identity.create").length === 1
    && value.commands.filter((row) => row.command === "identity.confirm_backup").length === 1, "prior_native_unknown_or_replay_refused");
  const provider = value.fresh_cpu_primary;
  need(provider?.status === "started" && provider.provider_closed === true && provider.model_requests === 0 && provider.provider_failed === false
    && provider.private_key_read === false && provider.provider_is_new_and_verifier_owned === true
    && /^internal_fresh_cpu_[a-f0-9]{24}$/.test(provider.channel_id ?? "") && /^http:\/\/127\.0\.0\.1:[0-9]+\/v1$/.test(provider.base_url ?? ""),
  "prior_provider_not_closed_or_request_seen");
  need(value.installed_cpu_speech === undefined && value.natural_exit === undefined && value.exit_acknowledgement === undefined
    && value.cdp_disconnected === true && equal(value.launch_arguments, ["--background"])
    && equal(value.background_window_observations?.map((row) => [row.phase, row.outcome, row.visible]),
      [["cdp_ready", "observed", false], ["identity_confirmed", "observed", false]]), "prior_cpu_or_exit_or_background_unknown");
  return value;
}

export async function inspectKnownSource() {
  const source = validateKnownSource(await pinned(KNOWN.source));
  const directory = dirname(KNOWN.source.path);
  await plain(directory, true); await plain(dirname(KNOWN.evidence_root), true);
  need(!(await native.exists(KNOWN.evidence_root)) && !(await native.exists(KNOWN.claim)), "new_evidence_or_single_continuation_claim_already_exists");
  const intent = await plain(join(directory, "fresh-cpu-primary-intents.jsonl")); need(intent.size === 0, "prior_primary_write_intent_refused");
  need(equal(JSON.parse(await readFile(join(directory, "fresh-cpu-primary.json"))), source.fresh_cpu_primary), "prior_provider_receipt_changed");
  need(!(await readdir(directory)).some((name) => name.startsWith("owner-installed-cpu-speech")), "prior_speech_artifact_refused");
  const first = await pinned(source.first_start_claim);
  need(first.kind === "one_independent_fresh_cpu_attempt_claim" && equal(first.fresh, source.fresh)
    && key(first.evidence_root) === key(directory) && first.automatic_reclaim_permitted === false, "original_first_start_claim_changed");
  const fresh = await inspectFresh(source.fresh, ROOT, { unstarted: false, target: source.target });
  need(key(join(fresh.installation, "yichen.exe")) === key(KNOWN.process.executable), "original_installation_changed");
  return { source, fresh, original_ref: KNOWN.source };
}

export async function continueOnOriginalProcess(context, { nativeApi = native, ownerApi = owners } = {}) {
  const { source, fresh } = context.inspection, { report, persist, root } = context;
  const exactProcess = async () => {
    const observed = await nativeApi.findOwnedProcess(KNOWN.process.executable);
    need(equal(observed, KNOWN.process), "original_live_process_creation_changed"); return observed;
  };
  await exactProcess();
  const peer = context.peer = await nativeApi.connectNative(KNOWN.debug_port, report, null, "http://tauri.localhost/");
  peer.persistObservation = persist;
  const call = (name, command, payload = {}) => {
    need(["identity.auth_status", "desktop.version_maintenance", "beichen.frontend_embed_info"].includes(command), "native_operation_out_of_scope");
    return nativeApi.invoke(peer, name, command, payload, { timeoutMs: 10_000 });
  };
  const auth = await call("identity_auth_status", "identity.auth_status");
  need(auth.phase === "authenticated" && auth.session_kind === "formal_device" && auth.person_id === KNOWN.identity.person_id
    && auth.device_id === KNOWN.identity.device_id && auth.personal_workspace_id === KNOWN.identity.workspace_id, "normal_original_identity_not_authenticated");
  const version = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
  need(version.release?.build_id === KNOWN.target.build_id && version.pending === null
    && key(version.program_root) === key(fresh.installation) && key(version.installation_root) === key(fresh.installation)
    && key(version.data_root) === key(fresh.data), "normal_original_build_or_data_changed");
  await exactProcess();
  const normalExit = async () => {
    const observed = await exactProcess();
    await nativeApi.normalExit(peer, root, "continued-cpu-normal-exit", observed, async () => {
      report.continuation_counters.normal_exit_dispatches++; await persist();
    });
    need(report.natural_exit?.status === "exited" && report.natural_exit.natural_exit_code === 0
      && equal(report.exit_acknowledgement, { kind: "acknowledged", accepted: true }), "normal_original_exit_not_proved");
    context.peer = null; report.cdp_disconnected = true;
  };
  await requireHiddenMainWindow(peer, report, "cdp_ready", { persist, onVisible: normalExit });
  const originReport = report.cpu_owner_phase = { registration: structuredClone(source.registration), counters: structuredClone(source.counters),
    first_start_claim: structuredClone(source.first_start_claim), application_process: structuredClone(source.application_process),
    original_lifecycle_counters_from_immutable_source_not_new_actions: true,
    commands: report.commands, owner_http_commands: report.owner_http_commands };
  const ownerContext = { call, native: nativeApi, peer, report: originReport, identity: auth,
    paths: { workspace: ROOT, root, fixtureRoot: dirname(fresh.installation), installation: fresh.installation, data: fresh.data } };
  report.same_original_owner_process_build_and_data_verified = true; await persist();
  await ownerApi.runFreshInstalledCpuSpeech(ownerContext, source.fresh, { preparePrimary: true, allowDefaultTemplates: true });
  need(originReport.installed_cpu_speech?.status === "passed" && originReport.fresh_cpu_primary?.model_requests === 0
    && originReport.fresh_cpu_primary.provider_closed === true, "cpu_phase_not_proved");
  await normalExit();
  report.status = "passed_scoped_cpu_and_natural_exit";
  report.full_fresh_acceptance_claimed = false;
}

export async function main(args = process.argv.slice(2)) {
  need(args.length === 1 && ["--preflight-only", "--execute"].includes(args[0]), "explicit_fixed_case_mode_required");
  const inspection = await inspectKnownSource();
  if (args[0] === "--preflight-only") {
    console.log(JSON.stringify({ kind: "known_cpu_precondition_readonly_preflight", status: "passed", source: KNOWN.source,
      expected_original_process: KNOWN.process, debug_port: KNOWN.debug_port, next_evidence: KNOWN.evidence_root, app_or_model_calls: 0 })); return;
  }
  native.assertNativePrerequisites(); await mkdir(KNOWN.evidence_root);
  const continuation = await claim(KNOWN.claim, { kind: "one_known_cpu_precondition_continuation", source: KNOWN.source,
    process: KNOWN.process, evidence_root: KNOWN.evidence_root, automatic_reclaim_permitted: false });
  const report = { schema_version: 1, kind: "internal_release_known_precondition_cpu_continuation", status: "HOLD_failed_or_unknown_no_replay",
    started_at_utc: new Date().toISOString(), source: KNOWN.source, continuation_claim: continuation, commands: [], owner_http_commands: [],
    continuation_counters: { app_starts: 0, identity_creates: 0, prior_model_or_synthesis_replays: 0, normal_exit_dispatches: 0 },
    original_output_completion: { status: "not_reattached", claimed: false, original_exec_session: KNOWN.original_exec_session,
      parent_must_drain_original_session: true, original_stdout_writer_finish_and_close_not_claimed: true },
    limits: ["Only the exact pinned zero-write precondition refusal on its still-authenticated original PID/creation time is continued.",
      "No App start, identity creation, original-receipt overwrite, credential read/copy, LLM request, synthesis replay or force termination.",
      "CPU and correlated natural exit are scoped evidence; original child stdout/stderr completion cannot be reattached across processes."] };
  const persist = () => writeFile(join(KNOWN.evidence_root, "session-progress.json"), JSON.stringify(report, null, 2) + "\n");
  const context = { inspection, report, persist, root: KNOWN.evidence_root };
  try { await persist(); await continueOnOriginalProcess(context); }
  catch (error) { report.failure = { code: safeCode(error) }; }
  finally {
    if (context.peer?.browser) {
      try { await context.peer.browser.close(); report.cdp_disconnected = !context.peer.browser.isConnected(); }
      catch { report.cdp_disconnected = false; }
    }
    report.completed_at_utc = new Date().toISOString();
    await writeFile(join(KNOWN.evidence_root, "receipt.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  }
  console.log(JSON.stringify({ status: report.status, failure: report.failure, receipt: join(KNOWN.evidence_root, "receipt.json") }));
  if (report.status !== "passed_scoped_cpu_and_natural_exit") process.exitCode = 1;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try { await main(); } catch (error) { console.error(safeCode(error)); process.exitCode = 1; }
}
