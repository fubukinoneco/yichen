import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import test from "node:test";
import { MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 as profile, MAINLINE_CURRENT_STAGED_FINAL_CYCLE as cycle,
  currentCandidateColdRoots, validateCurrentCandidateColdScope } from "./mainline-current-candidate-profile.mjs";
import { readCurrentCandidateSourceEvidence, validateHistoricalCatalogSource, requireNewProcessAfterSource, validateDescriptor }
  from "../../.validation/pdi-20261017/host-lifecycle.mjs";
import { createSyntheticHostRecovery } from "../../.validation/pdi-20261017/existing-synthetic-host-recovery.mjs";
import { correlateWireRoute, inspectCurrentRetainedGuest, signedNumericHostCandidates } from "./mainline-existing-host-two-client.mjs";

const json = async (path) => JSON.parse((await readFile(path, "utf8")).replace(/^\uFEFF/u, ""));
const previous = await json(cycle.latest_normal_predecessor.descriptor_path);
const descriptor = validateDescriptor({ ...previous, current_candidate_cycle: structuredClone(cycle) });
const baseline = (await json(profile.baseline_path)).baseline;
const history = await readCurrentCandidateSourceEvidence(descriptor);
const stable = createSyntheticHostRecovery({ root: descriptor.source_session_root, startMode: "descriptor_normal_lifecycle" }).stableServerMembers;
const prove = (value = history) => validateHistoricalCatalogSource(descriptor, value, baseline.server, stable, baseline);

test("staged final admits only the actual latest normal source directly, without replaying older normal history", () => {
  assert.deepEqual(Object.keys(history), ["directLatestNormal"]);
  const result = prove();
  assert.equal(result.historical_chain_replayed, false);
  assert.equal(result.latest_normal_predecessor.original_process.pid, 58072);
  for (const change of [
    (e) => { delete e.directLatestNormal.terminal; }, (e) => { e.directLatestNormal.report.identity.device_id = "0".repeat(32); },
    (e) => { e.directLatestNormal.report.restored.server.roles.pop(); },
    (e) => { e.directLatestNormal.report.restored.server.listener.tls_fingerprint = "0".repeat(64); },
    (e) => { e.directLatestNormal.report.child_completion.stdout.writer_finish = false; },
    (e) => { e.directLatestNormal.claim.root += "-other"; },
  ]) { const value = structuredClone(history); change(value); assert.throws(() => prove(value)); }
  const ticks = BigInt(history.directLatestNormal.report.original_process.creation_ticks_utc);
  assert.throws(() => requireNewProcessAfterSource({ creation_ticks_utc: String(ticks) }, { currentCandidateHistory: history }));
  requireNewProcessAfterSource({ creation_ticks_utc: String(ticks + 1n) }, { currentCandidateHistory: history });
  const roots = currentCandidateColdRoots(profile.kind, cycle); assert.equal(roots.length, 7);
  assert.equal(validateCurrentCandidateColdScope({ installation: profile.host_program_root, data: resolve(profile.source_session_root, "host-data"),
    oldWebview: resolve(profile.preauth_control_root, "host-webview"), extraOwnedWebviews: roots,
    ownedWebviewProfile: profile.kind, currentCandidateCycle: cycle }), "preflight_original_preauth_plus_seven_historical");
});

test("retained Guest has the original login and local-zero-effect refusal, not a fabricated login result", async () => {
  const guest = await inspectCurrentRetainedGuest();
  assert.equal(guest.original_process.pid, 30412); assert.equal(guest.identity.device_id, "738d1c7d47f629b8111a8444c95487e2");
  assert.equal(guest.preflight.cold.processes.length, 0);
  assert.equal(guest.original_exit_plan_refusal_preserved.code, "system_activity.workbench_busy");
});

test("actual same-IP TCP route is admitted only when signed numeric candidates and both-end wire identity agree", () => {
  const candidates = signedNumericHostCandidates(history.directLatestNormal.report.restored.server, history.directLatestNormal.handoff);
  assert.ok(candidates.length > 0);
  const at = Date.now(), target = new URL(candidates.find((value) => new URL(value).hostname !== "127.0.0.1") ?? candidates[0]);
  const hostEndpoint = `${target.hostname}:${target.port}`;
  const row = { timestamp_unix_ms: at, stage: "session.request", action: "conversation.directory", effect: "read_only", code: null,
    dispatch_started: true, message_id: "1".repeat(32), trace_id: "2".repeat(32), source_digest: "3".repeat(64), session_digest: "4".repeat(64) };
  const exported = (direction, endpoint) => ({ schema_version: 1, enabled: true, storage_error: null, dropped_records: 0, records_limit: 512,
    records: [{ ...row, direction, endpoint, ...(direction === "server_host" ? { connection_id: "real-owned-socket" } : {}) }] });
  const host = exported("server_host", `${target.hostname}:45678`), guest = exported("client", hostEndpoint);
  const result = correlateWireRoute(host, guest, null, at - 1, at + 1, candidates);
  assert.equal(result.actual_target_in_signed_candidates, true); assert.equal(result.distinct_ip_addresses_required, false);
  for (const change of [
    (h, g) => { g.records[0].endpoint = "203.0.113.42:4990"; },
    (h, g) => { h.records[0].trace_id = "9".repeat(32); },
    (h, g) => { h.records[0].connection_id = null; },
    (h, g) => { h.records[0].source_digest = "9".repeat(64); },
  ]) { const h = structuredClone(host), g = structuredClone(guest); change(h, g); assert.throws(() => correlateWireRoute(h, g, null, at - 1, at + 1, candidates)); }
  assert.throws(() => correlateWireRoute(host, guest, candidates[0], at - 1, at + 1));
});

test("staged final cold metadata has exactly eight roots in the real PowerShell scope resolver", async () => {
  const scope = { old: resolve(profile.preauth_control_root, "host-webview"), roots: currentCandidateColdRoots(profile.kind, cycle),
    installation: profile.host_program_root, data: resolve(profile.source_session_root, "host-data") };
  const script = `. 'I:\\yichen\\tools\\verify\\readonly-process-scope.ps1'
$s=$env:YICHEN_STAGED_SCOPE|ConvertFrom-Json
$r=Resolve-ReadonlyOwnedWebviewRoots -OldWebview $s.old -ExtraOwnedWebviews @($s.roots) -SessionsRoot 'I:\\yichen\\.validation\\pdi-20261017\\android-host-sessions' -OwnedWebviewProfile 'mainline_current_candidate_20261031_a03' -Installation $s.installation -Data $s.data -CurrentCandidateCycle 'mainline_current_candidate_20261031_a03_staged_final'
if($r.owned_webview_roots.Count -ne 8 -or $r.owned_webview_profile_scope -cne 'preflight_original_preauth_plus_seven_historical'){throw 'scope_mismatch'}
$t=$null;$e=$null;[void][Management.Automation.Language.Parser]::ParseFile('I:\\yichen\\.validation\\final-winwin-acceptance-20261031-a03\\observe-retained-guest-debug.ps1',[ref]$t,[ref]$e)
if($e.Count){throw 'debug_observer_parse_failure'}
'staged_final_scope_pass'`;
  const { stdout } = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", ["-NoProfile", "-Command", script],
    { windowsHide: true, timeout: 20000, env: { ...process.env, YICHEN_STAGED_SCOPE: JSON.stringify(scope) } });
  assert.match(stdout, /staged_final_scope_pass/);
});
