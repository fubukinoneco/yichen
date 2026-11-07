import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { promisify } from "node:util";
import test from "node:test";
import { MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 as profile,
  MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02 as cycle,
  validateCurrentCandidateCycle, currentCandidateDescriptorPath, currentCandidateColdRoots, validateCurrentCandidateColdScope }
  from "./mainline-current-candidate-profile.mjs";
import { validateDescriptor, readCurrentCandidateSourceEvidence, validateHistoricalCatalogSource,
  requireNewProcessAfterSource, coldProfileRoots, validateCurrentCandidateColdPreflight, readKnownCycle02PreAppColdRefusal }
  from "../../.validation/pdi-20261017/host-lifecycle.mjs";
import { createSyntheticHostRecovery } from "../../.validation/pdi-20261017/existing-synthetic-host-recovery.mjs";
import { waitForReadOnlyModelRoutes } from "../../.validation/final-winwin-acceptance-20261031-a03/runner.mjs";

const json = async (path) => JSON.parse((await readFile(path, "utf8")).replace(/^\uFEFF/u, ""));
const descriptor = validateDescriptor({ ...await json(profile.descriptor_path), current_candidate_cycle: structuredClone(cycle) });
const baseline = (await json(profile.baseline_path)).baseline;
const history = await readCurrentCandidateSourceEvidence(descriptor);
const stableMembers = createSyntheticHostRecovery({ root: descriptor.source_session_root, startMode: "descriptor_normal_lifecycle" }).stableServerMembers;
const prove = (evidence = history) => validateHistoricalCatalogSource(descriptor, evidence, baseline.server, stableMembers, baseline);

test("cycle02 is exact caller metadata for unchanged A03, not a new profile or reusable arbitrary source", () => {
  assert.equal(validateCurrentCandidateCycle(profile.kind, cycle), cycle);
  assert.equal(currentCandidateDescriptorPath(profile.kind, cycle), cycle.descriptor_path);
  assert.equal(currentCandidateDescriptorPath(profile.kind), profile.descriptor_path);
  assert.equal(descriptor.build_id, profile.build_id);
  assert.equal(descriptor.baseline_path, profile.baseline_path);
  const result = prove();
  assert.equal(result.cycle_normal_predecessor.normal_exit_and_complete_output, true);
  assert.equal(result.cycle_normal_predecessor.original_process.pid, 80128);
  assert.equal(result.latest_normal_predecessor.original_process.pid, 68192);
  for (const change of [(c) => { c.kind += "_other"; }, (c) => { c.descriptor_path += ".other"; },
    (c) => { c.latest_normal_predecessor.report_path = profile.previous_exit_path; }, (c) => { c.skip_normal_exit = true; }]) {
    const value = structuredClone(cycle); change(value); assert.throws(() => validateCurrentCandidateCycle(profile.kind, value));
  }
  assert.throws(() => validateCurrentCandidateCycle("mainline_current_candidate_20261031_a02", cycle));
});

test("cycle02 requires actual NoEffect then unique successful normal exit, complete output and original authority", () => {
  for (const change of [
    (e) => { delete e.cycleNormalPredecessor.terminal; },
    (e) => { delete e.cycleNormalPredecessor.childExit; },
    (e) => { e.cycleNormalPredecessor.noEffect.normal_exit_dispatched = true; },
    (e) => { e.cycleNormalPredecessor.normalExit.status = "unknown"; },
    (e) => { e.cycleNormalPredecessor.normalExit.id = e.cycleNormalPredecessor.noEffect.id; },
    (e) => { e.cycleNormalPredecessor.report.normal_close_holds.push({}); },
    (e) => { e.cycleNormalPredecessor.report.commands[8].command = "server.control.application_review"; },
    (e) => { e.cycleNormalPredecessor.report.child_completion.stderr.writer_close = false; },
    (e) => { e.cycleNormalPredecessor.report.current_startup.identity.device_id = "0".repeat(32); },
    (e) => { e.cycleNormalPredecessor.report.restored.server.members.pop(); },
    (e) => { e.cycleNormalPredecessor.report.restored.server.listener.tls_fingerprint = "0".repeat(64); },
    (e) => { e.cycleNormalPredecessor.claim.root = dirname(profile.previous_exit_path); },
  ]) { const value = structuredClone(history); change(value); assert.throws(() => prove(value)); }
  const ticks = BigInt(history.cycleNormalPredecessor.report.original_process.creation_ticks_utc);
  assert.throws(() => requireNewProcessAfterSource({ creation_ticks_utc: String(ticks) }, { currentCandidateHistory: history }));
  requireNewProcessAfterSource({ creation_ticks_utc: String(ticks + 1n) }, { currentCandidateHistory: history });
});

test("cycle02 cold scope adds only the actual last A03 WebView, with the exact new claim and seven total roots", async () => {
  const roots = currentCandidateColdRoots(profile.kind, cycle);
  assert.equal(roots.length, 6);
  assert.equal(currentCandidateColdRoots(profile.kind).length, 5);
  const scope = { installation: profile.host_program_root, data: resolve(profile.source_session_root, "host-data"),
    oldWebview: resolve(profile.preauth_control_root, "host-webview"), extraOwnedWebviews: [...roots],
    ownedWebviewProfile: profile.kind, currentCandidateCycle: cycle };
  assert.equal(validateCurrentCandidateColdScope(scope), "preflight_original_preauth_plus_six_historical");
  const profiles = coldProfileRoots(descriptor, { root: dirname(profile.previous_exit_path) });
  assert.deepEqual(profiles.extraOwnedWebviews, roots);
  const cold = { schema_version: 1, provider: "win32_toolhelp_readonly_v1", installation_root: scope.installation, data_root: scope.data,
    inventory_complete: true, scope_classification_complete: true, processes: [], unresolved_relevant_processes: [],
    writer_lock: { exists: true, exclusive_read_open: true, bytes_read: 0 }, postmaster_pid_exists: false,
    owned_webview_roots: [scope.oldWebview, ...roots], reviewed_owned_webview_profile: profile.kind,
    owned_webview_profile_scope: "preflight_original_preauth_plus_six_historical", reviewed_current_candidate_cycle: cycle.kind };
  validateCurrentCandidateColdPreflight(descriptor, cold);
  const wrong = structuredClone(scope); wrong.extraOwnedWebviews.pop(); assert.throws(() => validateCurrentCandidateColdScope(wrong));
  const claim = { schema_version: 1, root: resolve(dirname(scope.oldWebview), "../run-1793452000000-aabbccdd") };
  assert.equal(validateCurrentCandidateColdScope({ ...scope, oldWebview: resolve(claim.root, "host-webview") }, claim),
    "postflight_current_profile_plus_six_historical_preauth_preflight_reused");
  const script = `. 'I:\\yichen\\tools\\verify\\readonly-process-scope.ps1'
$s=$env:YICHEN_CYCLE_PURE_SCOPE|ConvertFrom-Json
$o=@{OldWebview=$s.oldWebview;ExtraOwnedWebviews=@($s.extraOwnedWebviews);SessionsRoot='I:\\yichen\\.validation\\pdi-20261017\\android-host-sessions';OwnedWebviewProfile=$s.ownedWebviewProfile;Installation=$s.installation;Data=$s.data;CurrentCandidateCycle=$s.currentCandidateCycle.kind}
$r=Resolve-ReadonlyOwnedWebviewRoots @o
if($r.owned_webview_roots.Count -ne 7 -or $r.owned_webview_profile_scope -cne 'preflight_original_preauth_plus_six_historical' -or $r.reviewed_current_candidate_cycle -cne $s.currentCandidateCycle.kind){throw 'scope_mismatch'}
$o.CurrentCandidateCycle='arbitrary_cycle'
try { Resolve-ReadonlyOwnedWebviewRoots @o; throw 'unexpected_pass' } catch { if($_.Exception.Message -cne 'test.readonly_exact_current_candidate_cycle_required'){throw} }
'cycle02_pure_scope_pass'`;
  const result = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", ["-NoProfile", "-Command", script],
    { windowsHide: true, timeout: 20000, env: { ...process.env, YICHEN_CYCLE_PURE_SCOPE: JSON.stringify(scope) } });
  assert.match(result.stdout, /cycle02_pure_scope_pass/);
});

test("readiness waits only for expected semantic force:false not_ready, then preserves the original channel gate", async () => {
  let reads = 0, time = 0;
  const peer = { record: {} };
  await waitForReadOnlyModelRoutes({}, peer, { now: () => time, pause: async (ms) => { time += ms; },
    observe: async () => { if (++reads <= 2) throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true }); } });
  assert.equal(reads, 3); assert.equal(time, 2000); assert.equal(peer.record.model_readiness.known_not_ready_reads, 2);
});

test("readiness refuses every other error immediately and has a fixed deadline without a business replay", async () => {
  for (const error of [new Error("beichen.frontend_embed_info: beichen.not_ready"),
    Object.assign(new Error("beichen.frontend_embed_info: beichen.unavailable"), { semantic: true }),
    new Error("mainline_two_client.enabled_model_route_refused")]) {
    let reads = 0;
    await assert.rejects(waitForReadOnlyModelRoutes({}, { record: {} }, { observe: async () => { reads++; throw error; } }), (e) => e === error);
    assert.equal(reads, 1);
  }
  let time = 0, reads = 0;
  await assert.rejects(waitForReadOnlyModelRoutes({}, { record: {} }, { timeoutMs: 2000, now: () => time,
    pause: async (ms) => { time += ms; }, observe: async () => { reads++;
      throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true }); } }), /readiness_deadline/);
  assert.equal(time, 2000); assert.equal(reads, 3);
});

test("final observer JSON forwards the approved cycle tag, and only the actual unconsumed pre-App missing-echo refusal is reusable", async () => {
  const refusal = await readKnownCycle02PreAppColdRefusal(descriptor);
  assert.equal(refusal.report.host_controller_completion.complete, true);
  assert.equal(refusal.report.peers.every((peer) => peer.commands.length === 0), true);
  assert.equal(refusal.diagnostic.cold.owned_webview_roots.length, 7);
  assert.equal(refusal.diagnostic.cold.reviewed_current_candidate_cycle, undefined);
  const script = `$tokens=$null;$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile('I:\\yichen\\tools\\verify\\readonly-process-observer.ps1',[ref]$tokens,[ref]$errors)
if($errors.Count){throw 'parse_error'}
$nodes=@($ast.FindAll({param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Extent.Text -like '*$result.reviewed_current_candidate_cycle =*'},$true))
if($nodes.Count -ne 1){throw 'unique_final_cycle_forwarder_required'}
$block=[scriptblock]::Create($nodes[0].Extent.Text)
$cycle='mainline_current_candidate_20261031_a03_cycle02';$webviews=@{reviewed_current_candidate_cycle=$cycle};$result=[ordered]@{}
. $block
$json=$result|ConvertTo-Json -Compress
if(($json|ConvertFrom-Json).reviewed_current_candidate_cycle -cne $cycle){throw 'final_json_dropped_cycle'}
$cycle='';$result=[ordered]@{};. $block
if($result.Contains('reviewed_current_candidate_cycle')){throw 'unexpected_cycle_on_old_profile'}
'final_cycle_json_forwarded'`;
  const result = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", ["-NoProfile", "-Command", script],
    { windowsHide: true, timeout: 20000 });
  assert.match(result.stdout, /final_cycle_json_forwarded/);
});
