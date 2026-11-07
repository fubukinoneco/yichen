import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createRequire, syncBuiltinESMExports } from "node:module";
import { resolve, toNamespacedPath } from "node:path";
import test from "node:test";
import { promisify } from "node:util";
import { MAINLINE_CURRENT_CANDIDATE_PROFILE as profile, MAINLINE_CURRENT_COLD_ROOTS,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01 as nextProfile, currentCandidateColdRoots,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02 as finalProfile,
  readCurrentCandidateColdScope, selectCurrentCandidateProfile, validateCurrentCandidateColdScope }
  from "./mainline-current-candidate-profile.mjs";

const sessions = resolve("I:/yichen/.validation/pdi-20261017/android-host-sessions");
const scope = () => ({ installation: profile.host_program_root, data: resolve(profile.source_session_root, "host-data"),
  oldWebview: resolve(profile.preauth_control_root, "host-webview"), extraOwnedWebviews: [...MAINLINE_CURRENT_COLD_ROOTS],
  ownedWebviewProfile: profile.kind });
const nextScope = () => ({ ...scope(), installation: nextProfile.host_program_root, ownedWebviewProfile: nextProfile.kind,
  extraOwnedWebviews: [...currentCandidateColdRoots(nextProfile.kind)] });
const finalScope = () => ({ ...scope(), installation: finalProfile.host_program_root, ownedWebviewProfile: finalProfile.kind,
  extraOwnedWebviews: [...currentCandidateColdRoots(finalProfile.kind)] });

test("A02 selects exact fresh pins and only its four reviewed historical roots", () => {
  assert.equal(selectCurrentCandidateProfile(finalProfile.kind), finalProfile);
  for (const kind of [finalProfile.kind.toUpperCase(), `${finalProfile.kind}_extra`]) assert.equal(selectCurrentCandidateProfile(kind), null);
  assert.equal(finalProfile.build_id, "b8ae73c92d9624fa137163e063849f67f0b0b4a82687399865f6dfdf24ad853d");
  assert.equal(finalProfile.host_program_root, resolve("I:/yichen/build/yichen-mainline-host-installed-20261031-a02"));
  assert.equal(finalProfile.guest_program_root, resolve("I:/yichen/.validation/current-release-core-20261031-a02/program"));
  assert.equal(finalProfile.host_install_receipt_path, resolve("I:/yichen/.validation/test-candidate-install-20261031-a03/host-fresh-install.json"));
  assert.equal(finalProfile.guest_install_receipt_path, resolve("I:/yichen/.validation/test-candidate-install-20261031-a03/guest-fresh-install.json"));
  assert.deepEqual(currentCandidateColdRoots(finalProfile.kind), [...MAINLINE_CURRENT_COLD_ROOTS,
    resolve(sessions, "run-1793391233709-5d020b0b/host-webview")]);
  for (const field of ["host_identity", "guest_identity", "source_session_root", "baseline_path", "previous_exit_path"])
    assert.deepEqual(finalProfile[field], nextProfile[field]);
  assert.equal(validateCurrentCandidateColdScope(finalScope()), "preflight_original_preauth_plus_four_historical");
  for (const change of [
    (s) => { s.installation = nextProfile.host_program_root; }, (s) => { s.ownedWebviewProfile = nextProfile.kind; },
    (s) => { s.data = finalProfile.guest_program_root; }, (s) => { s.extraOwnedWebviews.pop(); },
    (s) => { s.extraOwnedWebviews.reverse(); }, (s) => { s.extraOwnedWebviews[3] = s.extraOwnedWebviews[0]; },
    (s) => { s.extraOwnedWebviews[3] = resolve(sessions, "run-1793391233710-5d020b0b/host-webview"); },
    (s) => { s.extraOwnedWebviews.push(s.oldWebview); },
  ]) { const s = finalScope(); change(s); assert.throws(() => validateCurrentCandidateColdScope(s)); }
  assert.throws(() => validateCurrentCandidateColdScope({ ...nextScope(), extraOwnedWebviews: finalScope().extraOwnedWebviews }));
  const root = resolve(sessions, "run-1793400000001-ccddee00"), s = { ...finalScope(), oldWebview: resolve(root, "host-webview") };
  assert.equal(validateCurrentCandidateColdScope(s, { schema_version: 1, root }),
    "postflight_current_profile_plus_four_historical_preauth_preflight_reused");
  assert.throws(() => validateCurrentCandidateColdScope(s, { schema_version: 1, root: nextProfile.source_session_root }));
  const historical = s.extraOwnedWebviews[3];
  assert.throws(() => validateCurrentCandidateColdScope({ ...s, oldWebview: historical }, { schema_version: 1, root: resolve(historical, "..") }));
});

test("the selector admits only the two reviewed kinds without retargeting the historical export or source facts", () => {
  assert.equal(selectCurrentCandidateProfile(profile.kind), profile);
  assert.equal(selectCurrentCandidateProfile(nextProfile.kind), nextProfile);
  for (const kind of [undefined, null, "arbitrary", nextProfile.kind.toUpperCase(), `${nextProfile.kind}_extra`])
    assert.equal(selectCurrentCandidateProfile(kind), null);
  assert.equal(profile.kind, "mainline_current_candidate_20261030_a03");
  assert.equal(profile.build_id, "28c68a065147b8f925e23c55e55fcb1cde163545b15d0e6021a860f716d1f891");
  assert.equal(profile.manifest_sha256, "a7a18b18b6c393b3bf4595024025431dc890935d482bf29df7d517f156da2266");
  assert.equal(nextProfile.host_program_root, resolve("I:/yichen/build/yichen-mainline-host-installed-20261031-a01"));
  assert.equal(nextProfile.guest_program_root, resolve("I:/yichen/.validation/current-release-core-20261031-a01/program"));
  assert.equal(nextProfile.host_install_receipt_path, resolve("I:/yichen/.validation/test-candidate-install-20261031-a02/host-fresh-install.json"));
  assert.equal(nextProfile.guest_install_receipt_path, resolve("I:/yichen/.validation/test-candidate-install-20261031-a02/guest-fresh-install.json"));
  for (const key of ["source_session_root", "baseline_control_root", "baseline_path", "previous_exit_path", "preauth_control_root",
    "historical_descriptor_path", "historical_program_root", "historical_build_id", "historical_manifest_sha256",
    "closed_startup_report_path", "later_failed_report_path", "host_identity", "guest_identity"])
    assert.deepEqual(nextProfile[key], profile[key]);
  assert.deepEqual(currentCandidateColdRoots(nextProfile.kind), MAINLINE_CURRENT_COLD_ROOTS);
  assert.ok(Object.isFrozen(nextProfile) && Object.isFrozen(nextProfile.host_identity)
    && Object.isFrozen(currentCandidateColdRoots(nextProfile.kind)));
});

test("the new cold scope cannot borrow the old installation, another profile kind, Data or a different launch claim", () => {
  assert.equal(validateCurrentCandidateColdScope(nextScope()), "preflight_original_preauth_plus_three_historical");
  for (const change of [
    (s) => { s.installation = profile.host_program_root; }, (s) => { s.ownedWebviewProfile = profile.kind; },
    (s) => { s.installation = nextProfile.guest_program_root; },
    (s) => { s.data = resolve(nextProfile.guest_program_root, "data"); },
    (s) => { s.extraOwnedWebviews[2] = resolve(sessions, "run-1793308566169-3527b10a/host-webview"); },
  ]) { const value = nextScope(); change(value); assert.throws(() => validateCurrentCandidateColdScope(value)); }
  const root = resolve(sessions, "run-1793399999999-aabbccdd"), value = { ...nextScope(), oldWebview: resolve(root, "host-webview") };
  assert.equal(validateCurrentCandidateColdScope(value, { schema_version: 1, root }),
    "postflight_current_profile_plus_three_historical_preauth_preflight_reused");
  assert.throws(() => validateCurrentCandidateColdScope(value));
  assert.throws(() => validateCurrentCandidateColdScope(value, { schema_version: 1, root: profile.source_session_root }));
});

test("postflight claim reads use each selected exact descriptor once, and preflight reads neither claim", async () => {
  const fs = createRequire(import.meta.url)("node:fs/promises"), original = fs.readFile, calls = [];
  const roots = [resolve(sessions, "run-1793399999999-aabbccdd"), resolve(sessions, "run-1793400000000-bbccddee"),
    resolve(sessions, "run-1793400000001-ccddee00")];
  fs.readFile = async (path) => {
    calls.push(path);
    const index = [profile, nextProfile, finalProfile].findIndex((p) => path === `${p.descriptor_path}.attempt.json`);
    assert.notEqual(index, -1);
    return Buffer.from(JSON.stringify({ schema_version: 1, root: roots[index] }));
  };
  syncBuiltinESMExports();
  try {
    for (const [index, p] of [profile, nextProfile, finalProfile].entries()) {
      const value = [scope, nextScope, finalScope][index]();
      await readCurrentCandidateColdScope(value);
      assert.equal(calls.length, index);
      await readCurrentCandidateColdScope({ ...value, oldWebview: resolve(roots[index], "host-webview") });
      assert.equal(calls.at(-1), `${p.descriptor_path}.attempt.json`);
    }
    await assert.rejects(readCurrentCandidateColdScope({ ...nextScope(), oldWebview: resolve(roots[0], "host-webview") }), /original launch claim/);
    await assert.rejects(readCurrentCandidateColdScope({ ...finalScope(), oldWebview: resolve(roots[1], "host-webview") }), /original launch claim/);
    assert.deepEqual(calls, [`${profile.descriptor_path}.attempt.json`, `${nextProfile.descriptor_path}.attempt.json`,
      `${finalProfile.descriptor_path}.attempt.json`,
      `${nextProfile.descriptor_path}.attempt.json`, `${finalProfile.descriptor_path}.attempt.json`]);
  } finally { fs.readFile = original; syncBuiltinESMExports(); }
});

test("the only third-extra profile binds the reviewed Host/Data and all three exact historical roots", () => {
  assert.equal(validateCurrentCandidateColdScope(scope()), "preflight_original_preauth_plus_three_historical");
  assert.equal(validateCurrentCandidateColdScope({ ...scope(), installation: toNamespacedPath(profile.host_program_root) }),
    "preflight_original_preauth_plus_three_historical");
  for (const change of [
    (s) => { s.ownedWebviewProfile = "any-profile"; }, (s) => { s.installation = profile.guest_program_root; },
    (s) => { s.data = resolve(profile.guest_program_root, "data"); },
    (s) => { s.extraOwnedWebviews.pop(); }, (s) => { s.extraOwnedWebviews.push(s.oldWebview); },
    (s) => { s.extraOwnedWebviews[2] = s.extraOwnedWebviews[0]; },
    (s) => { s.extraOwnedWebviews.reverse(); },
    (s) => { s.extraOwnedWebviews[2] = resolve(sessions, "run-1793308566169-3527b10a/host-webview"); },
  ]) {
    const value = scope(); change(value); assert.throws(() => validateCurrentCandidateColdScope(value));
  }
});

test("postflight reuses the old preauth cold fact and replaces only its root with the exact new descriptor's original launch", () => {
  const root = resolve(sessions, "run-1793399999999-aabbccdd"), value = { ...scope(), oldWebview: resolve(root, "host-webview") };
  assert.equal(validateCurrentCandidateColdScope(value, { schema_version: 1, root }),
    "postflight_current_profile_plus_three_historical_preauth_preflight_reused");
  assert.throws(() => validateCurrentCandidateColdScope(value), /original launch claim/);
  assert.throws(() => validateCurrentCandidateColdScope(value, { schema_version: 1, root: profile.source_session_root }));
  assert.throws(() => validateCurrentCandidateColdScope({ ...value, oldWebview: MAINLINE_CURRENT_COLD_ROOTS[0] },
    { schema_version: 1, root: resolve(MAINLINE_CURRENT_COLD_ROOTS[0], "..") }));
});

test("both native callers keep their default zero/two-extra behavior and only the named exact profile can supply three", async () => {
  const childProcess = createRequire(import.meta.url)("node:child_process"), original = childProcess.execFile, calls = [];
  const fake = () => { throw new Error("Only the promisified fixture path is permitted"); };
  fake[promisify.custom] = async (_executable, args, options) => {
    const env = options.env, extra = JSON.parse(env.YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS);
    calls.push({ args, env });
    const current = env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE;
    return { stdout: JSON.stringify({ schema_version: 1, provider: "win32_toolhelp_readonly_v1",
      inventory_scope: "toolhelp_pid_parent_name_snapshot_only", inventory_complete: true, scope_classification_complete: true,
      processes: [], unresolved_relevant_processes: [], owned_process_observer_preflight: { supported: true },
      late_readiness_supported: false, owned_webview_roots: [env.YICHEN_SYNTHETIC_PROBE_OLD_WEBVIEW, ...extra],
      ...(current ? { reviewed_owned_webview_profile: current, owned_webview_profile_scope: "preflight_original_preauth_plus_three_historical" } : {}) }) };
  };
  childProcess.execFile = fake; syncBuiltinESMExports();
  try {
    for (const path of ["./native-session.mjs?current-profile-fixture", "../../.validation/r14-20261017/native-session.mjs?current-profile-fixture"]) {
      const native = await import(path), value = scope();
      const ordinary = { installation: resolve("I:/yichen/.validation/unit-program"), data: resolve("I:/yichen/.validation/unit-data"),
        oldWebview: resolve("I:/yichen/.validation/unit-webview") };
      await native.observeScopedCold(ordinary);
      assert.equal(calls.at(-1).env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE, "");
      assert.equal(calls.at(-1).env.YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS, "[]");
      await native.observeScopedCold({ ...ordinary, extraOwnedWebviews: value.extraOwnedWebviews.slice(0, 2) });
      const count = calls.length;
      await assert.rejects(native.observeScopedCold({ ...ordinary, extraOwnedWebviews: value.extraOwnedWebviews }), /bounded array/);
      await assert.rejects(native.observeScopedCold({ ...value, installation: profile.guest_program_root }), /Exact current-candidate/);
      assert.equal(calls.length, count, "Invalid scope must not invoke even the mocked observer");
      await native.observeScopedCold(value);
      assert.equal(calls.at(-1).env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE, profile.kind);
      assert.equal(JSON.parse(calls.at(-1).env.YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS).length, 3);
    }
  } finally { childProcess.execFile = original; syncBuiltinESMExports(); }
});

test("both PowerShell pure scope resolvers retain default limit2 and reject every nonexact named third root", {
  skip: process.platform !== "win32",
}, async () => {
  const script = String.raw`
$ErrorActionPreference='Stop'
$results=@()
foreach($module in @('tools/verify/readonly-process-scope.ps1','.validation/r14-20261017/readonly-process-scope.ps1')) {
  . (Join-Path 'I:\yichen' $module)
  $sessions='I:\yichen\.validation\pdi-20261017\android-host-sessions'
  $old=Join-Path $sessions 'run-1792421562416-31dc6cf4\host-webview'
  $roots=@((Join-Path $sessions 'run-1792951807411-2986f9a0\host-webview'),
    (Join-Path $sessions 'run-1793306108782-3d32d624\host-webview'),(Join-Path $sessions 'run-1793308566168-3527b10a\host-webview'))
  $plain=Resolve-ReadonlyOwnedWebviewRoots -OldWebview $old -ExtraOwnedWebviews $roots[0..1] -SessionsRoot $sessions
  if($plain.owned_webview_roots.Count -ne 3 -or $plain.Contains('reviewed_owned_webview_profile')){throw 'default_changed'}
  $rejected=0
  try{Resolve-ReadonlyOwnedWebviewRoots -OldWebview $old -ExtraOwnedWebviews $roots -SessionsRoot $sessions;throw 'unexpected_pass'}
  catch{if($_.Exception.Message -ne 'test.readonly_extra_webview_root_limit_exceeded'){throw};$rejected++}
  $options=@{OldWebview=$old;ExtraOwnedWebviews=$roots;SessionsRoot=$sessions;OwnedWebviewProfile='mainline_current_candidate_20261030_a03';
    Installation='I:\yichen\build\yichen-mainline-host-installed-20261030-a02';Data=(Join-Path $sessions 'run-1792392288505-80bde6dd\host-data')}
  $pre=Resolve-ReadonlyOwnedWebviewRoots @options
  if($pre.owned_webview_roots.Count -ne 4 -or $pre.owned_webview_profile_scope -ne 'preflight_original_preauth_plus_three_historical'){throw 'preflight_failed'}
  foreach($kind in @('profile','installation','data','extra_count','duplicate','arbitrary','missing_current_claim')){
    $changed=$options.Clone()
    switch($kind){
      'profile'{$changed.OwnedWebviewProfile='other'}
      'installation'{$changed.Installation='I:\yichen\build\other'}
      'data'{$changed.Data='I:\yichen\data'}
      'extra_count'{$changed.ExtraOwnedWebviews=@($roots[0..1])}
      'duplicate'{$changed.ExtraOwnedWebviews=@($roots[0],$roots[1],$roots[0])}
      'arbitrary'{$changed.ExtraOwnedWebviews=@($roots[0],$roots[1],(Join-Path $sessions 'run-1793308566169-3527b10a\host-webview'))}
      'missing_current_claim'{$changed.OldWebview=Join-Path $sessions 'run-1793399999999-aabbccdd\host-webview'}
    }
    try{Resolve-ReadonlyOwnedWebviewRoots @changed;throw 'unexpected_pass'}
    catch{if($_.Exception.Message -notlike 'test.readonly_*'){throw};$rejected++}
  }
  $options.CurrentLaunchRoot=Join-Path $sessions 'run-1793399999999-aabbccdd'
  $options.OldWebview=Join-Path $options.CurrentLaunchRoot 'host-webview'
  $post=Resolve-ReadonlyOwnedWebviewRoots @options
  if($post.owned_webview_roots.Count -ne 4 -or $post.owned_webview_profile_scope -ne 'postflight_current_profile_plus_three_historical_preauth_preflight_reused'){throw 'postflight_failed'}
  $results+=@{module=$module;rejected=$rejected;preflight_roots=$pre.owned_webview_roots;postflight_roots=$post.owned_webview_roots}
}
ConvertTo-Json -InputObject $results -Depth 5 -Compress
`;
  const result = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
    ["-NoProfile", "-Command", script], { windowsHide: true, timeout: 15000, maxBuffer: 65536 });
  const rows = JSON.parse(result.stdout.replace(/^\uFEFF/u, ""));
  assert.equal(rows.length, 2);
  assert.ok(rows.every((row) => row.rejected === 8 && row.preflight_roots.length === 4 && row.postflight_roots.length === 4));
});

test("the new tools native caller rejects mismatched scope before its single mocked observer invocation", async () => {
  const childProcess = createRequire(import.meta.url)("node:child_process"), original = childProcess.execFile, calls = [];
  const fake = () => { throw new Error("Only the promisified fixture path is permitted"); };
  fake[promisify.custom] = async (_executable, args, options) => {
    calls.push({ args, options });
    const env = options.env;
    return { stdout: JSON.stringify({ schema_version: 1, provider: "win32_toolhelp_readonly_v1",
      inventory_scope: "toolhelp_pid_parent_name_snapshot_only", inventory_complete: true, scope_classification_complete: true,
      processes: [], unresolved_relevant_processes: [], owned_process_observer_preflight: { supported: true },
      late_readiness_supported: false, owned_webview_roots: [env.YICHEN_SYNTHETIC_PROBE_OLD_WEBVIEW,
        ...JSON.parse(env.YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS)],
      reviewed_owned_webview_profile: env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE,
      owned_webview_profile_scope: env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE === finalProfile.kind
        ? "preflight_original_preauth_plus_four_historical" : "preflight_original_preauth_plus_three_historical" }) };
  };
  childProcess.execFile = fake; syncBuiltinESMExports();
  try {
    const native = await import("./native-session.mjs?next-profile-fixture");
    await assert.rejects(native.observeScopedCold({ ...nextScope(), installation: profile.host_program_root }));
    await assert.rejects(native.observeScopedCold({ ...nextScope(), allowUninitializedPostgres: true }), /initialized original cluster/);
    assert.equal(calls.length, 0);
    await native.observeScopedCold(nextScope());
    assert.equal(calls.length, 1);
    assert.equal(calls[0].options.env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE, nextProfile.kind);
    assert.equal(calls[0].args.includes("-AllowUninitializedPostgres"), false);
    await assert.rejects(native.observeScopedCold({ ...finalScope(), extraOwnedWebviews: nextScope().extraOwnedWebviews }));
    assert.equal(calls.length, 1);
    await native.observeScopedCold(finalScope());
    assert.equal(calls.length, 2);
    assert.equal(calls[1].options.env.YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE, finalProfile.kind);
    assert.equal(JSON.parse(calls[1].options.env.YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS).length, 4);
  } finally { childProcess.execFile = original; syncBuiltinESMExports(); }
});

test("the tools PowerShell resolver maps both kinds to distinct installations and descriptor claims without scanning", {
  skip: process.platform !== "win32",
}, async () => {
  const script = String.raw`
$ErrorActionPreference='Stop'
. 'I:\yichen\tools\verify\readonly-process-scope.ps1'
$sessions='I:\yichen\.validation\pdi-20261017\android-host-sessions'
$roots=@((Join-Path $sessions 'run-1792951807411-2986f9a0\host-webview'),
  (Join-Path $sessions 'run-1793306108782-3d32d624\host-webview'),(Join-Path $sessions 'run-1793308566168-3527b10a\host-webview'))
$kinds=@('mainline_current_candidate_20261030_a03','mainline_current_candidate_20261031_a01','mainline_current_candidate_20261031_a02')
$installs=@('I:\yichen\build\yichen-mainline-host-installed-20261030-a02','I:\yichen\build\yichen-mainline-host-installed-20261031-a01','I:\yichen\build\yichen-mainline-host-installed-20261031-a02')
$claims=@('I:\yichen\.validation\mainline-winwin-existing-20261030-a03\host.instance-descriptor.json.attempt.json',
  'I:\yichen\.validation\mainline-winwin-existing-20261031-a01\host.instance-descriptor.json.attempt.json',
  'I:\yichen\.validation\mainline-winwin-existing-20261031-a02\host.instance-descriptor.json.attempt.json')
$launches=@((Join-Path $sessions 'run-1793399999999-aabbccdd'),(Join-Path $sessions 'run-1793400000000-bbccddee'),(Join-Path $sessions 'run-1793400000001-ccddee00'))
$script:claimReads=[Collections.Generic.List[string]]::new()
function Get-Item {
  [CmdletBinding()]param([string]$LiteralPath,[switch]$Force)
  if($LiteralPath -cnotin $claims){throw 'unexpected_claim_path'}
  [pscustomobject]@{PSIsContainer=$false;Length=256;Attributes=[IO.FileAttributes]::Normal}
}
function Get-Content {
  [CmdletBinding()]param([string]$LiteralPath,[switch]$Raw)
  $script:claimReads.Add($LiteralPath)
  $index=[Array]::IndexOf($claims,$LiteralPath)
  if($index -lt 0){throw 'unexpected_claim_path'}
  ConvertTo-Json -InputObject @{schema_version=1;root=$launches[$index]} -Compress
}
$rejected=0
for($index=0;$index -lt 3;$index++){
  $extras=@($roots);$count='three'
  if($index -eq 2){$extras+=Join-Path $sessions 'run-1793391233709-5d020b0b\host-webview';$count='four'}
  $options=@{OldWebview=(Join-Path $sessions 'run-1792421562416-31dc6cf4\host-webview');ExtraOwnedWebviews=$extras;
    SessionsRoot=$sessions;OwnedWebviewProfile=$kinds[$index];Installation=$installs[$index];
    Data=(Join-Path $sessions 'run-1792392288505-80bde6dd\host-data')}
  $pre=Resolve-ReadonlyOwnedWebviewRoots @options
  if($pre.owned_webview_roots.Count -ne (1+$extras.Count) -or $pre.owned_webview_profile_scope -cne ('preflight_original_preauth_plus_'+$count+'_historical')){throw 'preflight_failed'}
  if($index -eq 2){
    foreach($case in @('missing','reorder','duplicate','arbitrary','extra','historical_as_current','a01_extra')){
      $bad=$options.Clone();$values=@($extras)
      switch($case){
        'missing'{$values=@($roots)}
        'reorder'{$values=@($extras[3],$extras[1],$extras[2],$extras[0])}
        'duplicate'{$values[3]=$extras[0]}
        'arbitrary'{$values[3]=Join-Path $sessions 'run-1793391233710-5d020b0b\host-webview'}
        'extra'{$values+=Join-Path $sessions 'run-1793400000002-ddeeff00\host-webview'}
        'historical_as_current'{$bad.OldWebview=$extras[3];$bad.CurrentLaunchRoot=Split-Path $extras[3]}
        'a01_extra'{$bad.OwnedWebviewProfile=$kinds[1];$bad.Installation=$installs[1]}
      }
      $bad.ExtraOwnedWebviews=$values
      try{Resolve-ReadonlyOwnedWebviewRoots @bad;throw 'unexpected_pass'}
      catch{if($_.Exception.Message -notlike 'test.readonly_*'){throw};$rejected++}
    }
  }
  $wrong=$options.Clone();$wrong.Installation=$installs[($index+1)%3]
  try{Resolve-ReadonlyOwnedWebviewRoots @wrong;throw 'unexpected_pass'}
  catch{if($_.Exception.Message -ne 'test.readonly_exact_current_candidate_profile_required'){throw};$rejected++}
  $options.CurrentLaunchRoot=Get-ReadonlyCurrentCandidateLaunchRoot -OwnedWebviewProfile $kinds[$index]
  if($options.CurrentLaunchRoot -ine $launches[$index]){throw 'claim_binding_failed'}
  $options.OldWebview=Join-Path $launches[$index] 'host-webview'
  $post=Resolve-ReadonlyOwnedWebviewRoots @options
  if($post.owned_webview_profile_scope -cne ('postflight_current_profile_plus_'+$count+'_historical_preauth_preflight_reused')){throw 'postflight_failed'}
  $options.CurrentLaunchRoot=$launches[($index+1)%3]
  try{Resolve-ReadonlyOwnedWebviewRoots @options;throw 'unexpected_pass'}
  catch{if($_.Exception.Message -ne 'test.readonly_current_candidate_original_launch_profile_required'){throw};$rejected++}
}
try{Get-ReadonlyCurrentCandidateLaunchRoot -OwnedWebviewProfile 'MAINLINE_CURRENT_CANDIDATE_20261031_A01';throw 'unexpected_pass'}
catch{if($_.Exception.Message -ne 'test.readonly_exact_current_candidate_profile_required'){throw};$rejected++}
ConvertTo-Json -InputObject @{rejected=$rejected;claim_reads=$script:claimReads.ToArray()} -Depth 4 -Compress
`;
  const result = await promisify(execFile)("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
    ["-NoProfile", "-Command", script], { windowsHide: true, timeout: 15000, maxBuffer: 65536 });
  const value = JSON.parse(result.stdout.replace(/^\uFEFF/u, ""));
  assert.equal(value.rejected, 14);
  assert.deepEqual(value.claim_reads, [profile, nextProfile, finalProfile].map((p) => `${p.descriptor_path}.attempt.json`));
});
