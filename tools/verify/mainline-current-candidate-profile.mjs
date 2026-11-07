import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { dirname, resolve, toNamespacedPath } from "node:path";
import { isDeepStrictEqual } from "node:util";

const repository = resolve("I:/yichen");
const sessions = resolve(repository, ".validation/pdi-20261017/android-host-sessions");
const freeze = (value) => {
  for (const child of Object.values(value)) if (child && typeof child === "object") freeze(child);
  return Object.freeze(value);
};
const key = (path) => toNamespacedPath(resolve(path)).toLowerCase();
const same = (a, b) => typeof a === "string" && typeof b === "string" && key(a) === key(b);

// This is one reviewed test pair, not a catalog/schema upgrade policy or a general caller grant.
export const MAINLINE_CURRENT_CANDIDATE_PROFILE = freeze({
  kind: "mainline_current_candidate_20261030_a03",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261030-a03/host.instance-descriptor.json"),
  host_program_root: resolve(repository, "build/yichen-mainline-host-installed-20261030-a02"),
  guest_program_root: resolve(repository, ".validation/current-release-core-20261030-a01/program"),
  build_id: "28c68a065147b8f925e23c55e55fcb1cde163545b15d0e6021a860f716d1f891",
  manifest_sha256: "a7a18b18b6c393b3bf4595024025431dc890935d482bf29df7d517f156da2266",
  expected_version: "0.0.0",
  host_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261030-a03/host-fresh-install.json"),
  guest_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261030-a04/guest-fresh-install.json"),
  source_session_root: resolve(sessions, "run-1792392288505-80bde6dd"),
  baseline_control_root: resolve(sessions, "run-1792951807411-2986f9a0"),
  baseline_path: resolve(sessions, "run-1792951807411-2986f9a0/capture-27a28ab969c3bb0273d40c016319c323.json"),
  previous_exit_path: resolve(sessions, "run-1792951807411-2986f9a0/session-report.json"),
  preauth_control_root: resolve(sessions, "run-1792421562416-31dc6cf4"),
  historical_descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261030-a02/host.instance-descriptor.json"),
  historical_program_root: resolve(repository, "build/yichen-mainline-winwin-host-20261030-a01"),
  historical_build_id: "8e8a96c030f7a139d80ced30917d84b126d7b58ee52d39e8eb47306f723286f4",
  historical_manifest_sha256: "53d8327698ce87a797be76cf578951d40c599b8a769fa5de5b1c3c17f8f98f12",
  closed_startup_report_path: resolve(sessions, "run-1793306108782-3d32d624/session-report.json"),
  later_failed_report_path: resolve(sessions, "run-1793308566168-3527b10a/session-report.json"),
  host_identity: {
    person_id: "33a36d77933e61d876ae896165cc794555fbf4132e6ac4d6f547ad12ef1180be",
    device_id: "67c7e9ba42e27b13a17e83ef52f02b80",
    personal_workspace_id: "bc8834bc73022b9530bb9838017dab50",
  },
  guest_identity: {
    person_id: "aaf5ddf4b1c5b2c4459089303c971d44d95b7ccbc5730b5d83399b23906328ad",
    personal_workspace_id: "e6b2c14f56529040856fbc0681336b5a",
  },
});

export const MAINLINE_CURRENT_COLD_ROOTS = Object.freeze([
  resolve(dirname(MAINLINE_CURRENT_CANDIDATE_PROFILE.previous_exit_path), "host-webview"),
  resolve(dirname(MAINLINE_CURRENT_CANDIDATE_PROFILE.closed_startup_report_path), "host-webview"),
  resolve(dirname(MAINLINE_CURRENT_CANDIDATE_PROFILE.later_failed_report_path), "host-webview"),
]);

export const MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01 = freeze({
  ...MAINLINE_CURRENT_CANDIDATE_PROFILE,
  kind: "mainline_current_candidate_20261031_a01",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261031-a01/host.instance-descriptor.json"),
  host_program_root: resolve(repository, "build/yichen-mainline-host-installed-20261031-a01"),
  guest_program_root: resolve(repository, ".validation/current-release-core-20261031-a01/program"),
  build_id: "3d0473da17ad02c35f1d5b71e716acc6698880e7603fccab1fc4fa6475542f81",
  manifest_sha256: "d89826d855022a87ed3c152eefe17fb38c4682427fcf1ea6a9e7ca5912826365",
  expected_version: "0.0.0",
  host_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261031-a02/host-fresh-install.json"),
  guest_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261031-a02/guest-fresh-install.json"),
});

export const MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02 = freeze({
  ...MAINLINE_CURRENT_CANDIDATE_PROFILE,
  kind: "mainline_current_candidate_20261031_a02",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261031-a02/host.instance-descriptor.json"),
  host_program_root: resolve(repository, "build/yichen-mainline-host-installed-20261031-a02"),
  guest_program_root: resolve(repository, ".validation/current-release-core-20261031-a02/program"),
  build_id: "b8ae73c92d9624fa137163e063849f67f0b0b4a82687399865f6dfdf24ad853d",
  manifest_sha256: "be80ab820445716d7f0c80c7896df91fbbe8e95b1313e54ddc925bc82180852b",
  expected_version: "0.0.0",
  host_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261031-a03/host-fresh-install.json"),
  guest_install_receipt_path: resolve(repository, ".validation/test-candidate-install-20261031-a03/guest-fresh-install.json"),
});

export const MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 = freeze({
  ...MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02,
  kind: "mainline_current_candidate_20261031_a03",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261031-a03/host.instance-descriptor.json"),
  latest_normal_predecessor: {
    report_path: resolve(sessions, "run-1793426127193-3f72c673/session-report.json"),
    descriptor_path: MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02.descriptor_path,
    attempt_path: `${MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02.descriptor_path}.attempt.json`,
    terminal_path: resolve(sessions, "run-1793426127193-3f72c673/controller-terminal.json"),
    child_exit_path: resolve(sessions, "run-1793426127193-3f72c673/app-child-exit-observed.json"),
  },
});

// One approved successor of the same A03 pair; package/source policy remains the A03 profile.
export const MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02 = freeze({
  kind: "mainline_current_candidate_20261031_a03_cycle02",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-existing-20261031-a03-cycle02/host.instance-descriptor.json"),
  latest_normal_predecessor: {
    report_path: resolve(sessions, "run-1793448915569-41743aaf/session-report.json"),
    descriptor_path: MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.descriptor_path,
    attempt_path: `${MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.descriptor_path}.attempt.json`,
    terminal_path: resolve(sessions, "run-1793448915569-41743aaf/controller-terminal.json"),
    child_exit_path: resolve(sessions, "run-1793448915569-41743aaf/app-child-exit-observed.json"),
    no_effect_response_path: resolve(sessions, "run-1793448915569-41743aaf/test-control/response-ea9860cc5e30e26948db4163ec504a81.json"),
    normal_exit_response_path: resolve(sessions, "run-1793448915569-41743aaf/test-control/response-006f88fb115cea9a008e06cec7c3ce41.json"),
  },
});

export const MAINLINE_CURRENT_STAGED_FINAL_CYCLE = freeze({
  kind: "mainline_current_candidate_20261031_a03_staged_final",
  descriptor_path: resolve(repository, ".validation/mainline-winwin-staged-20261031-a01/host.instance-descriptor.json"),
  direct_latest_normal: true,
  additional_owned_webview_roots: [resolve(sessions, "run-1793448915569-41743aaf/host-webview")],
  latest_normal_predecessor: {
    report_path: resolve(sessions, "run-1793449948562-d1d4279a/session-report.json"),
    descriptor_path: MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02.descriptor_path,
    attempt_path: `${MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02.descriptor_path}.attempt.json`,
    terminal_path: resolve(sessions, "run-1793449948562-d1d4279a/controller-terminal.json"),
    child_exit_path: resolve(sessions, "run-1793449948562-d1d4279a/app-child-exit-observed.json"),
    no_effect_response_path: resolve(sessions, "run-1793449948562-d1d4279a/test-control/response-abf54a07eb7365b4a368ca6535e88554.json"),
    normal_exit_response_path: resolve(sessions, "run-1793449948562-d1d4279a/test-control/response-0243c202096948b75e1e691c833e54e1.json"),
  },
});

export function validateCurrentCandidateCycle(kind, cycle) {
  if (cycle === undefined || cycle === null) return null;
  assert.ok(kind === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.kind
    && [MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02, MAINLINE_CURRENT_STAGED_FINAL_CYCLE]
      .some((value) => isDeepStrictEqual(cycle, value)), "Exact approved A03 successor cycle required");
  return cycle.direct_latest_normal ? MAINLINE_CURRENT_STAGED_FINAL_CYCLE : MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02;
}

export function currentCandidateDescriptorPath(kind, cycle) {
  const p = selectCurrentCandidateProfile(kind);
  assert.ok(p, "Exact current-candidate profile kind required");
  return validateCurrentCandidateCycle(kind, cycle)?.descriptor_path ?? p.descriptor_path;
}

export function selectCurrentCandidateProfile(kind) {
  if (kind === MAINLINE_CURRENT_CANDIDATE_PROFILE.kind) return MAINLINE_CURRENT_CANDIDATE_PROFILE;
  if (kind === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01.kind) return MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01;
  if (kind === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02.kind) return MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02;
  if (kind === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.kind) return MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03;
  return null;
}

export function currentCandidateColdRoots(kind, cycle) {
  const p = selectCurrentCandidateProfile(kind);
  assert.ok(p, "Exact current-candidate profile kind required");
  const successor = validateCurrentCandidateCycle(kind, cycle);
  if (p === MAINLINE_CURRENT_CANDIDATE_PROFILE) return MAINLINE_CURRENT_COLD_ROOTS;
  return Object.freeze([
    resolve(dirname(p.previous_exit_path), "host-webview"),
    resolve(dirname(p.closed_startup_report_path), "host-webview"),
    resolve(dirname(p.later_failed_report_path), "host-webview"),
    // The A01 actual App exited via supplemental typed close; its failed controller report is unchanged.
    ...([MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03].includes(p)
      ? [resolve(sessions, "run-1793391233709-5d020b0b/host-webview")] : []),
    ...(p === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03
      ? [resolve(dirname(p.latest_normal_predecessor.report_path), "host-webview")] : []),
    ...(successor ? [resolve(dirname(successor.latest_normal_predecessor.report_path), "host-webview")] : []),
    ...(successor?.additional_owned_webview_roots ?? []),
  ]);
}

export function validateCurrentCandidateColdScope(scope, launchClaim = null) {
  const p = selectCurrentCandidateProfile(scope.ownedWebviewProfile);
  assert.ok(p, "Exact current-candidate profile kind required");
  const successor = validateCurrentCandidateCycle(p.kind, scope.currentCandidateCycle);
  const roots = currentCandidateColdRoots(p.kind, successor);
  const count = successor?.direct_latest_normal ? "seven" : successor ? "six" : p === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 ? "five"
    : p === MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02 ? "four" : "three";
  assert.ok(scope.ownedWebviewProfile === p.kind && same(scope.installation, p.host_program_root)
    && same(scope.data, resolve(p.source_session_root, "host-data"))
    && Array.isArray(scope.extraOwnedWebviews) && scope.extraOwnedWebviews.length === roots.length
    && scope.extraOwnedWebviews.every((path, index) => same(path, roots[index])),
  "Exact current-candidate Host and the reviewed historical WebView roots are required");
  const preauthProfile = resolve(p.preauth_control_root, "host-webview");
  if (same(scope.oldWebview, preauthProfile)) return `preflight_original_preauth_plus_${count}_historical`;
  const root = dirname(scope.oldWebview);
  assert.ok(same(dirname(root), sessions) && /^run-[0-9]{13}-[a-f0-9]{8}$/u.test(root.split(/[\\/]/u).at(-1))
    && same(scope.oldWebview, resolve(root, "host-webview"))
    && !roots.some((path) => same(path, scope.oldWebview))
    && launchClaim?.schema_version === 1 && same(launchClaim.root, root),
  "Postflight current WebView root must be bound to this exact descriptor's original launch claim");
  return `postflight_current_profile_plus_${count}_historical_preauth_preflight_reused`;
}

export async function readCurrentCandidateColdScope(scope) {
  const p = selectCurrentCandidateProfile(scope.ownedWebviewProfile);
  assert.ok(p, "Exact current-candidate profile kind required");
  validateCurrentCandidateColdScope({ ...scope, oldWebview: resolve(p.preauth_control_root, "host-webview") });
  let claim = null;
  if (!same(scope.oldWebview, resolve(p.preauth_control_root, "host-webview"))) {
    const bytes = await readFile(`${currentCandidateDescriptorPath(p.kind, scope.currentCandidateCycle)}.attempt.json`);
    assert.ok(bytes.length > 0 && bytes.length <= 16384, "Bounded exact descriptor launch claim required");
    claim = JSON.parse(bytes.toString("utf8").replace(/^\uFEFF/u, ""));
  }
  return validateCurrentCandidateColdScope(scope, claim);
}
