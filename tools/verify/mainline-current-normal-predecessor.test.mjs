import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { promisify } from "node:util";
import test from "node:test";
import { MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02 as prior,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 as profile,
  currentCandidateColdRoots, validateCurrentCandidateColdScope, selectCurrentCandidateProfile }
  from "./mainline-current-candidate-profile.mjs";
import { validateDescriptor, candidateInspectionExpected, readCurrentCandidateSourceEvidence,
  validateHistoricalCatalogSource, requireNewProcessAfterSource, validateServerCatalogRestoration,
  coldProfileRoots, validateCurrentCandidateColdPreflight } from "../../.validation/pdi-20261017/host-lifecycle.mjs";
import { createSyntheticHostRecovery } from "../../.validation/pdi-20261017/existing-synthetic-host-recovery.mjs";
import { assertReapplicationEligible, assertPreparedNoAppContinuation } from "../../.validation/final-winwin-acceptance-20261031-a03/runner.mjs";

const json = async (path) => JSON.parse((await readFile(path, "utf8")).replace(/^\uFEFF/u, ""));
const original = await json(prior.descriptor_path);
const descriptor = validateDescriptor({ ...original, current_candidate_profile: structuredClone(profile) });
const baseline = (await json(profile.baseline_path)).baseline;
const history = await readCurrentCandidateSourceEvidence(descriptor);
const stableMembers = createSyntheticHostRecovery({ root: descriptor.source_session_root,
  startMode: "descriptor_normal_lifecycle" }).stableServerMembers;
const prove = (value = history, d = descriptor) => validateHistoricalCatalogSource(d, value,
  baseline.server, stableMembers, baseline);

test("A03 retains the original capture and pins a separate actual A02 normal predecessor", () => {
  assert.equal(selectCurrentCandidateProfile(profile.kind), profile);
  assert.equal(profile.build_id, prior.build_id);
  assert.equal(profile.baseline_path, prior.baseline_path);
  assert.equal(profile.previous_exit_path, prior.previous_exit_path);
  assert.notEqual(profile.descriptor_path, prior.descriptor_path);
  assert.equal(candidateInspectionExpected(descriptor).expectedModelAssets, "embedded");
  const result = prove();
  assert.equal(result.latest_normal_predecessor.normal_exit_and_complete_output, true);
  assert.equal(result.latest_normal_predecessor.capture_not_invented, true);
  assert.equal(result.later_failed_startup.normal_exit_proven, false);
  assert.equal(history.latestNormalPredecessor.report.captures?.length ?? 0, 0);
});

test("latest normal provenance refuses missing output, source substitution, lifecycle failure and rewritten authority", () => {
  for (const change of [
    (e) => { delete e.latestNormalPredecessor; },
    (e) => { delete e.latestNormalPredecessor.terminal; },
    (e) => { delete e.latestNormalPredecessor.childExit; },
    (e) => { e.latestNormalPredecessor.report.child_completion.stdout.writer_finish = false; },
    (e) => { e.latestNormalPredecessor.claim.root = dirname(profile.previous_exit_path); },
    (e) => { e.latestNormalPredecessor.report.candidate = `${prior.host_program_root}-other`; },
    (e) => { e.latestNormalPredecessor.report.identity.device_id = "0".repeat(32); },
    (e) => { e.latestNormalPredecessor.report.source_session_root = `${prior.source_session_root}-other`; },
    (e) => { e.latestNormalPredecessor.report.state = "unknown_owned_host_preserved"; },
    (e) => { e.latestNormalPredecessor.terminal.normal_exit_proven = false; },
    (e) => { e.latestNormalPredecessor.report.authentication.outcome = "unknown"; },
    (e) => { e.latestNormalPredecessor.report.commands[5].command = "server.application_approve"; },
    (e) => { e.latestNormalPredecessor.report.restored.server.roles.pop(); },
    (e) => { e.latestNormalPredecessor.report.restored.server.content.push({ content_id: "yichen.reader" }); },
    (e) => { e.latestNormalPredecessor.report.restored.trust.applications.push({ application_id: "unreviewed" }); },
    (e) => { e.latestNormalPredecessor.handoff.server_snapshot.listener.tls_fingerprint = "0".repeat(64); },
  ]) { const value = structuredClone(history); change(value); assert.throws(() => prove(value)); }
  assert.throws(() => validateHistoricalCatalogSource(descriptor, history, baseline.server, stableMembers), /baseline_required/);
  const d = structuredClone(descriptor); d.current_candidate_profile.latest_normal_predecessor.report_path += ".other";
  assert.throws(() => prove(history, d), /exact_current_candidate_profile/);
});

test("A03 requires its process to be newer than A02, not merely newer than the old failure", () => {
  const ticks = BigInt(history.latestNormalPredecessor.report.original_process.creation_ticks_utc);
  const source = { currentCandidateHistory: history };
  for (const value of [ticks, ticks - 1n]) assert.throws(() => requireNewProcessAfterSource({ creation_ticks_utc: String(value) }, source));
  requireNewProcessAfterSource({ creation_ticks_utc: String(ticks + 1n) }, source);
});

test("A03 preserves exact five-item catalog and rejects any additional permission or membership change", () => {
  const current = history.latestNormalPredecessor.report.restored.server;
  assert.equal(current.content.length, 5);
  validateServerCatalogRestoration(descriptor, current, baseline.server, stableMembers);
  for (const change of [
    (s) => { s.content.pop(); }, (s) => { s.content.push({ content_id: "extra" }); },
    (s) => { s.members.pop(); }, (s) => { s.roles[0].permissions = []; },
    (s) => { s.listener.tls_fingerprint = "0".repeat(64); },
  ]) { const value = structuredClone(current); change(value); assert.throws(() => validateServerCatalogRestoration(descriptor, value, baseline.server, stableMembers)); }
});

test("A03 cold proof is exactly the original preauth plus five reviewed roots; old A02 scope stays unchanged", async () => {
  const roots = currentCandidateColdRoots(profile.kind);
  assert.equal(roots.length, 5);
  assert.equal(currentCandidateColdRoots(prior.kind).length, 4);
  const scope = { installation: profile.host_program_root, data: resolve(profile.source_session_root, "host-data"),
    oldWebview: resolve(profile.preauth_control_root, "host-webview"), extraOwnedWebviews: [...roots], ownedWebviewProfile: profile.kind };
  assert.equal(validateCurrentCandidateColdScope(scope), "preflight_original_preauth_plus_five_historical");
  assert.deepEqual(coldProfileRoots(descriptor, { root: dirname(profile.previous_exit_path) }).extraOwnedWebviews, roots);
  const cold = { schema_version: 1, provider: "win32_toolhelp_readonly_v1", installation_root: scope.installation,
    data_root: scope.data, inventory_complete: true, scope_classification_complete: true, processes: [],
    unresolved_relevant_processes: [], writer_lock: { exists: true, exclusive_read_open: true, bytes_read: 0 }, postmaster_pid_exists: false,
    owned_webview_roots: [scope.oldWebview, ...roots], reviewed_owned_webview_profile: profile.kind,
    owned_webview_profile_scope: "preflight_original_preauth_plus_five_historical" };
  validateCurrentCandidateColdPreflight(descriptor, cold);
  for (const change of [(s) => { s.extraOwnedWebviews.pop(); }, (s) => { s.extraOwnedWebviews.reverse(); },
    (s) => { s.ownedWebviewProfile = prior.kind; }, (s) => { s.installation += "-other"; }]) {
    const value = structuredClone(scope); change(value); assert.throws(() => validateCurrentCandidateColdScope(value));
  }
  const script = `. 'I:\\yichen\\tools\\verify\\readonly-process-scope.ps1'
$inputValue=$env:YICHEN_A03_PURE_SCOPE|ConvertFrom-Json
$options=@{OldWebview=$inputValue.oldWebview;ExtraOwnedWebviews=@($inputValue.extraOwnedWebviews);SessionsRoot='I:\\yichen\\.validation\\pdi-20261017\\android-host-sessions';OwnedWebviewProfile=$inputValue.ownedWebviewProfile;Installation=$inputValue.installation;Data=$inputValue.data}
$result=Resolve-ReadonlyOwnedWebviewRoots @options
if($result.owned_webview_roots.Count -ne 6 -or $result.owned_webview_profile_scope -cne 'preflight_original_preauth_plus_five_historical'){throw 'scope_mismatch'}
$options.ExtraOwnedWebviews=$options.ExtraOwnedWebviews[0..3]
try { Resolve-ReadonlyOwnedWebviewRoots @options; throw 'unexpected_pass' } catch { if($_.Exception.Message -cne 'test.readonly_exact_current_candidate_profile_required'){throw} }
'a03_pure_scope_pass'`;
  const { stdout } = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
    ["-NoProfile", "-Command", script], { windowsHide: true, timeout: 20000,
      env: { ...process.env, YICHEN_A03_PURE_SCOPE: JSON.stringify(scope) } });
  assert.match(stdout, /a03_pure_scope_pass/);
});

test("same-name reapplication never runs over active membership, current pending or an existing local connection", () => {
  const now = 1793446000000, identity = { device_id: "9".repeat(32) };
  const control = { initialized: true, stale: false, workspace_id: "a".repeat(32), members: [], pending_applications: [{
    application_id: "c80f57a632eca427c954cab327d464f1", status: "pending_review", expires_at_unix_ms: now - 1,
    display_name: "WINWIN-A02-1ad3206977a8", device_name: "Synthetic f14" }] };
  const snapshot = { workspaces: { entries: [{ workspace_id: profile.guest_identity.personal_workspace_id }] } };
  assert.equal(assertReapplicationEligible(control, identity, snapshot, now).original_application_expired_or_absent, true);
  for (const change of [
    (c, s) => { c.members.push({ status: "active", devices: [{ device_id: identity.device_id }] }); },
    (c, s) => { c.pending_applications[0].expires_at_unix_ms = now + 1; },
    (c, s) => { s.workspaces.entries.push({ workspace_id: c.workspace_id }); },
  ]) {
    const c = structuredClone(control), s = structuredClone(snapshot); change(c, s);
    assert.throws(() => assertReapplicationEligible(c, identity, s, now), /existing_guest_state/);
  }
});

test("exact prepared A03 continuation only accepts the original pre-App fixture refusal with no attempt or effects", async () => {
  const root = dirname(profile.descriptor_path);
  const preparation = { host: await json(profile.descriptor_path), guest: await json(resolve(root, "guest.instance-descriptor.json")),
    report: await json(resolve(root, "preparation.json")) };
  const failure = await json(resolve(root, "report.json"));
  const facts = { attempt_exists: false, controller_output_exists: false, cold_preflight_exists: false,
    dialogs_entries: [], host_media_entries: [], guest_media_entries: [], host_temp_entries: [], guest_temp_entries: [],
    host_downloads_entries: [], guest_downloads_entries: [] };
  assertPreparedNoAppContinuation(preparation, failure, facts);
  for (const change of [
    (p, r, f) => { f.attempt_exists = true; }, (p, r, f) => { f.controller_output_exists = true; },
    (p, r, f) => { f.host_media_entries.push("partial.png"); },
    (p, r, f) => { r.host_controller = { pid: 1 }; }, (p, r, f) => { r.peers[1].commands.push({}); },
    (p, r, f) => { r.registration = {}; }, (p, r, f) => { r.dialogs.push({}); },
    (p, r, f) => { p.host.identity.person_id = "0".repeat(64); },
    (p, r, f) => { p.guest.target_locator = "https://127.0.0.1:4990"; },
    (p, r, f) => { p.report.programs.guest.payload_inspected = false; },
  ]) {
    const p = structuredClone(preparation), r = structuredClone(failure), f = structuredClone(facts); change(p, r, f);
    assert.throws(() => assertPreparedNoAppContinuation(p, r, f));
  }
});
