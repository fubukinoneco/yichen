import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { isIP } from "node:net";
import { assertNoEnabledModelRoutes, hasUnknown, ordinaryPath } from "./mainline-two-client.mjs";
import { invoke as nativeInvoke, pathKey, findOwnedProcess } from "./native-session.mjs";
import { assertSyntheticCaseRoot, readPublishedRoom } from "./winwin-communication-cases.mjs";
import { validateDescriptor, readSourceEvidence, validateSource, validateDescriptorCycle,
  MAINLINE_CATALOG_TRANSITION, MAINLINE_CURRENT_CANDIDATE_PROFILE, readClosedCatalogStartupEvidence,
  readCurrentCandidateSourceEvidence, validateHistoricalCatalogSource }
  from "../../.validation/pdi-20261017/host-lifecycle.mjs";
import { inspectCandidate } from "../../.validation/pdi-20261017/verify-r16-authenticated-candidate.mjs";
import { scopeOf } from "../../.validation/pdi-20261017/r16-android-personal-contracts.mjs";
import { createSyntheticHostRecovery } from "../../.validation/pdi-20261017/existing-synthetic-host-recovery.mjs";
import { selectCurrentCandidateProfile, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03,
  validateCurrentCandidateCycle, currentCandidateDescriptorPath, MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02,
  MAINLINE_CURRENT_STAGED_FINAL_CYCLE }
  from "./mainline-current-candidate-profile.mjs";

export { MAINLINE_CURRENT_CANDIDATE_PROFILE, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01,
  MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03 };

const WORKSPACE = resolve("I:/yichen");
const SESSIONS = resolve(WORKSPACE, ".validation/pdi-20261017/android-host-sessions");
export const REVIEWED_SOURCE = Object.freeze({
  descriptor: resolve(WORKSPACE, ".validation/pdi-20261017/unified-20261020/windows-ui-a18-final-20261026-r01/instance-descriptor.json"),
  data: resolve(SESSIONS, "run-1792392288505-80bde6dd/host-data"),
  previousExit: resolve(SESSIONS, "run-1792951807411-2986f9a0/session-report.json"),
  capture: resolve(SESSIONS, "run-1792951807411-2986f9a0/capture-27a28ab969c3bb0273d40c016319c323.json"),
});
export const U104_GUEST_SOURCE = Object.freeze({
  report: resolve(WORKSPACE, ".validation/local-joint-acceptance-u104-20261030-a01/report.json"),
  data: resolve(WORKSPACE, ".validation/source-initialization-f14-abi-20261029-a02/client/data"),
  program: resolve(WORKSPACE, ".validation/local-joint-acceptance-u104-20261030-a01/installation"),
  profile: resolve(WORKSPACE, ".validation/source-initialization-f14-abi-20261029-a02/client/webview"),
});
const HEX = /^[a-f0-9]{64}$/u;
const VERSION = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/u;
const same = (a, b) => pathKey(a) === pathKey(b);
const inside = (root, path) => {
  const part = relative(resolve(root), resolve(path));
  return !!part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`);
};
const overlaps = (a, b) => same(a, b) || inside(a, b) || inside(b, a);
const need = (condition, code) => assert.ok(condition, `mainline_existing_host.${code}`);

export function parseArguments(args) {
  const values = new Map();
  const switches = new Set(["--inspect-source", "--prepare", "--reviewed-catalog-transition"]);
  const inputs = new Set(["--workspace", "--host-candidate", "--guest-candidate", "--expected-build-id",
    "--expected-manifest-sha256", "--output-root", "--guest-source", "--expected-version", "--reviewed-profile"]);
  for (let i = 0; i < args.length; i++) {
    const key = args[i];
    need(switches.has(key) || inputs.has(key), "unknown_argument");
    need(!values.has(key), "duplicate_argument");
    if (switches.has(key)) values.set(key, true);
    else {
      const value = args[++i];
      need(typeof value === "string" && value.length > 0 && !value.startsWith("--"), "argument_value_required");
      values.set(key, value);
    }
  }
  need(values.has("--inspect-source") !== values.has("--prepare"), "one_preparation_mode_required");
  need(values.has("--workspace") && same(values.get("--workspace"), WORKSPACE), "reviewed_workspace_required");
  if (values.has("--inspect-source")) {
    need(values.size === 2, "source_inspection_has_no_preparation_inputs");
    return { mode: "inspect-source", workspace: WORKSPACE };
  }
  for (const key of inputs) if (!["--guest-source", "--expected-version", "--reviewed-profile"].includes(key)) need(values.has(key), "explicit_preparation_inputs_required");
  need(!values.has("--guest-source") || ["fresh", "u104"].includes(values.get("--guest-source")), "explicit_guest_source_required");
  need(!values.has("--expected-version") || VERSION.test(values.get("--expected-version")), "explicit_package_version_required");
  need(!values.has("--reviewed-profile") || selectCurrentCandidateProfile(values.get("--reviewed-profile")) !== null,
    "exact_current_candidate_profile_required");
  need(["--host-candidate", "--guest-candidate"].every((key) => isAbsolute(values.get(key))), "absolute_program_roots_required");
  need(HEX.test(values.get("--expected-build-id")) && HEX.test(values.get("--expected-manifest-sha256")), "package_seals_required");
  return { mode: "prepare", workspace: WORKSPACE, hostCandidate: resolve(values.get("--host-candidate")),
    guestCandidate: resolve(values.get("--guest-candidate")), outputRoot: resolve(WORKSPACE, values.get("--output-root")),
    buildId: values.get("--expected-build-id"), manifestSha256: values.get("--expected-manifest-sha256"),
    ...(values.has("--guest-source") ? { guestSource: values.get("--guest-source") } : {}),
    ...(values.has("--reviewed-catalog-transition") ? { reviewedCatalogTransition: true } : {}),
    ...(values.has("--reviewed-profile") ? { reviewedProfile: values.get("--reviewed-profile") } : {}),
    ...(values.has("--expected-version") ? { expectedVersion: values.get("--expected-version") } : {}) };
}

async function publicJson(path, maximum = 16_384) {
  need((await ordinaryPath(path, "file")).size <= maximum, "descriptor_too_large");
  return JSON.parse((await readFile(path, "utf8")).replace(/^\uFEFF/u, ""));
}

function completedOutput(complete, pid) {
  need(complete?.complete === true && complete.timed_out === false
    && Array.isArray(complete.missing_facts) && complete.missing_facts.length === 0
    && complete.spawn_error === null && complete.child_error === null && complete.first_failure === null
    && complete.child_exit?.code === 0 && complete.child_exit.signal === null
    && complete.child_close?.code === 0 && complete.child_close.signal === null && complete.pid === pid
    && [complete.stdout, complete.stderr].every((stream) => stream?.readable_present === true && stream.readable_end === true
      && stream.readable_close === true && stream.writer_present === true && stream.writer_finish === true && stream.writer_close === true
      && stream.readable_error === null && stream.writer_error === null), "previous_output_incomplete");
}

export async function inspectU104GuestSource(workspace = WORKSPACE, { readReport = publicJson } = {}) {
  need(same(workspace, WORKSPACE), "reviewed_workspace_required");
  const report = await readReport(U104_GUEST_SOURCE.report, 16 * 1024 * 1024);
  need(report.schema_version === 1 && report.status === "completed_with_ui_evidence_and_gaps" && report.peers?.length === 1
    && report.exit_observation === "normal_exit_owned_completion_scoped_cold_proven"
    && report.restrictions?.identity_creation === false && report.restrictions.server_initialization === false
    && report.restrictions.login_replay === false && report.restrictions.forced_termination === false
    && report.restrictions.model_requests === 0, "exact_u104_normal_source_required");
  const peer = report.peers[0], cold = report.postflight_cold;
  need(peer.label === "u104-local-joint" && same(peer.data_root, U104_GUEST_SOURCE.data)
    && same(peer.executable, resolve(U104_GUEST_SOURCE.program, "yichen.exe"))
    && peer.identity?.session_kind === "formal_device" && peer.identity.device_created === false
    && HEX.test(peer.identity.person_id) && /^[a-f0-9]{32}$/u.test(peer.identity.personal_workspace_id)
    && peer.natural_exit?.code === 0 && peer.natural_exit.signal === null
    && peer.process?.exit?.code === 0 && peer.process.exit.signal === null, "u104_identity_and_exit_binding_required");
  completedOutput(peer.output_completion, peer.process.pid);
  need(cold?.schema_version === 1 && cold.provider === "win32_toolhelp_readonly_v1"
    && same(cold.installation_root, U104_GUEST_SOURCE.program) && same(cold.data_root, U104_GUEST_SOURCE.data)
    && cold.inventory_complete === true && cold.scope_classification_complete === true
    && Array.isArray(cold.processes) && cold.processes.length === 0
    && Array.isArray(cold.unresolved_relevant_processes) && cold.unresolved_relevant_processes.length === 0
    && cold.writer_lock?.exists === true && cold.writer_lock.exclusive_read_open === true && cold.writer_lock.bytes_read === 0
    && cold.postmaster_pid_exists === false && Array.isArray(cold.owned_webview_roots) && cold.owned_webview_roots.length === 1
    && same(cold.owned_webview_roots[0], U104_GUEST_SOURCE.profile),
  "u104_historical_cold_required");
  return { source_report_path: U104_GUEST_SOURCE.report, source_data_root: U104_GUEST_SOURCE.data,
    source_program_root: U104_GUEST_SOURCE.program, source_webview_roots: cold.owned_webview_roots,
    identity: { person_id: peer.identity.person_id, personal_workspace_id: peer.identity.personal_workspace_id },
    historical_normal_exit_and_cold: true, historical_device_id: null, current_cold_observed: false };
}

// Reuse the historical validators; this is a new source view, not a rewritten old run.
export async function inspectReviewedSource(workspace = WORKSPACE,
  { readDescriptor = publicJson, readEvidence = readSourceEvidence } = {}) {
  need(same(workspace, WORKSPACE), "reviewed_workspace_required");
  const original = validateDescriptor(await readDescriptor(REVIEWED_SOURCE.descriptor));
  need(same(resolve(original.source_session_root, "host-data"), REVIEWED_SOURCE.data), "reviewed_data_required");
  need(!original.abnormal_predecessor && !original.view_required, "normal_source_preparation_only");
  const { adoption: _historicalAdoption, ...normal } = original;
  const descriptor = validateDescriptor({ ...normal, baseline_control_root: dirname(REVIEWED_SOURCE.capture),
    baseline_path: REVIEWED_SOURCE.capture, previous_exit_path: REVIEWED_SOURCE.previousExit });
  const source = await readEvidence(descriptor);
  const baseline = validateSource(descriptor, source);
  completedOutput(source.previousExit.child_completion, source.previousExit.original_process.pid);
  return { descriptor, source, baseline, summary: {
    kind: "mainline_existing_host_source_inspection", status: "historical_source_admitted_only", runtime_ready: false,
    source_descriptor: REVIEWED_SOURCE.descriptor, data_root: REVIEWED_SOURCE.data,
    previous_exit: REVIEWED_SOURCE.previousExit, baseline_capture: REVIEWED_SOURCE.capture,
    identity: descriptor.identity, server_id: baseline.server.server_id, workspace_id: baseline.server.workspace_id,
    current_cold_observed: false, current_authentication_observed: false, current_material_load_observed: false,
    actual_tcp_route_observed: false, app_starts: 0, secret_reads: 0, model_requests: 0,
  } };
}

function targetLocator(baseline) {
  const addresses = baseline.server.listener.listen_addresses.map((address) => new URL(address));
  need(addresses.length > 0 && addresses.every((address) => address.protocol === "https:"
    && !address.username && !address.password && address.port && address.port === addresses[0].port), "source_listener_port_required");
  return `https://127.0.0.2:${addresses[0].port}`;
}

const defaults = { inspectSource: inspectReviewedSource, inspectGuestSource: inspectU104GuestSource,
  inspectCandidate, readClosedCatalogStartupEvidence, readCurrentCandidateSourceEvidence,
  readInstallReceipt: publicJson, ordinaryPath, lstat, mkdir, writeFile };

export async function preflightPreparation(options, ports = defaults) {
  need(options.mode === "prepare" && same(options.workspace, WORKSPACE), "explicit_preparation_required");
  need(["fresh", "u104"].includes(options.guestSource ?? "fresh"), "explicit_guest_source_required");
  need(options.reviewedCatalogTransition === undefined || options.reviewedCatalogTransition === true && options.guestSource === "u104",
    "reviewed_catalog_transition_is_exact_existing_pair_only");
  const currentProfile = options.reviewedProfile === undefined ? null : selectCurrentCandidateProfile(options.reviewedProfile);
  need(options.reviewedProfile === undefined || currentProfile !== null, "exact_current_candidate_preparation_required");
  const currentCycle = validateCurrentCandidateCycle(currentProfile?.kind, options.reviewedCycle);
  if (currentProfile) need(options.reviewedProfile === currentProfile.kind && !options.reviewedCatalogTransition
    && options.guestSource === "u104" && same(options.hostCandidate, currentProfile.host_program_root)
    && same(options.guestCandidate, currentProfile.guest_program_root)
    && same(resolve(options.outputRoot, "host.instance-descriptor.json"), currentCandidateDescriptorPath(currentProfile.kind, currentCycle))
    && options.buildId === currentProfile.build_id && options.manifestSha256 === currentProfile.manifest_sha256
    && options.expectedVersion === currentProfile.expected_version, "exact_current_candidate_preparation_required");
  need(HEX.test(options.buildId) && HEX.test(options.manifestSha256), "package_seals_required");
  need(VERSION.test(options.expectedVersion ?? "0.1.0"), "explicit_package_version_required");
  need([options.hostCandidate, options.guestCandidate, options.outputRoot].every((path) => typeof path === "string"
    && isAbsolute(path)), "absolute_preparation_paths_required");
  const output = resolve(options.outputRoot), validation = resolve(WORKSPACE, ".validation");
  if (options.reviewedCatalogTransition) need(same(resolve(output, "host.instance-descriptor.json"), MAINLINE_CATALOG_TRANSITION.descriptor_path),
    "catalog_transition_single_preparation_root_required");
  need(inside(validation, output), "dedicated_validation_output_required");
  need(inside(resolve(WORKSPACE, "build"), options.hostCandidate), "legacy_host_candidate_boundary_required");
  need(inside(WORKSPACE, options.guestCandidate), "workspace_guest_candidate_required");
  need(!overlaps(options.hostCandidate, options.guestCandidate), "independent_program_roots_required");
  const guestSourceData = options.guestSource === "u104" ? U104_GUEST_SOURCE.data : resolve(output, "guest-data");
  for (const path of [options.hostCandidate, options.guestCandidate, REVIEWED_SOURCE.data,
    ...(options.guestSource === "u104" ? [guestSourceData] : [])]) {
    need(!overlaps(output, path), "output_source_overlap_refused");
  }
  await ports.ordinaryPath(dirname(output), "directory");
  try { await ports.lstat(output); need(false, "fresh_output_required_no_adoption"); }
  catch (error) { if (error.code !== "ENOENT") throw error; }
  const inspected = await ports.inspectSource(options.workspace);
  const existingGuest = options.guestSource === "u104" ? await ports.inspectGuestSource(options.workspace) : null;
  if (existingGuest) for (const key of ["person_id", "personal_workspace_id"])
    need(existingGuest.identity[key] !== inspected.descriptor.identity[key], "independent_u104_guest_required");
  if (currentProfile) {
    assert.deepEqual(inspected.descriptor.identity, currentProfile.host_identity, "mainline_existing_host.exact_current_host_identity_required");
    assert.deepEqual(existingGuest.identity, currentProfile.guest_identity, "mainline_existing_host.exact_current_guest_identity_required");
  }
  const expected = { buildId: options.buildId, manifestSha256: options.manifestSha256, expectedVersion: options.expectedVersion ?? "0.1.0",
    ...([MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01.kind, MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02.kind,
      MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.kind]
      .includes(currentProfile?.kind) ? { expectedModelAssets: "embedded" } : {}) };
  const programs = {};
  for (const [label, root] of [["host", options.hostCandidate], ["guest", options.guestCandidate]]) {
    need(!overlaps(root, REVIEWED_SOURCE.data) && !overlaps(root, guestSourceData), "program_source_data_overlap_refused");
    const proof = await ports.inspectCandidate({ workspace: options.workspace, candidate: root }, expected);
    need(same(proof.program_root, root) && proof.build_id === options.buildId
      && proof.manifest_sha256 === options.manifestSha256, "package_proof_mismatch");
    programs[label] = { program_root: root, build_id: proof.build_id, manifest_sha256: proof.manifest_sha256, version: expected.expectedVersion,
      payload_inspected: true, native_installation_binding_observed: false };
    if (currentProfile) {
      const receiptPath = currentProfile[`${label}_install_receipt_path`], receipt = await ports.readInstallReceipt(receiptPath);
      need(receipt?.schema_version === 1 && receipt.status === "installed" && same(receipt.target_root, root)
        && receipt.build_id === expected.buildId && receipt.manifest_sha256 === expected.manifestSha256
        && receipt.version === expected.expectedVersion && Number.isSafeInteger(receipt.program_file_count) && receipt.program_file_count > 0
        && receipt.data_created === false && receipt.application_started === false && receipt.overwrote_existing === false,
      "exact_current_install_receipt_required");
      programs[label].installation_receipt_path = receiptPath;
      programs[label].create_only_installation_observed = true;
    }
  }
  const host = validateDescriptor({ ...inspected.descriptor, candidate: options.hostCandidate,
    build_id: options.buildId, manifest_sha256: options.manifestSha256, expected_version: expected.expectedVersion, window_id: "mainline-winwin-existing-host",
    ...(options.reviewedCatalogTransition ? { catalog_transition: structuredClone(MAINLINE_CATALOG_TRANSITION) } : {}),
    ...(currentProfile ? { current_candidate_profile: structuredClone(currentProfile) } : {}),
    ...(currentCycle ? { current_candidate_cycle: structuredClone(currentCycle) } : {}) });
  if (host.catalog_transition) validateSource(host, { ...inspected.source,
    closedCatalogStartup: await ports.readClosedCatalogStartupEvidence(host) });
  let historicalCatalogSource;
  if (currentProfile) {
    const history = await ports.readCurrentCandidateSourceEvidence(host);
    validateSource(host, { ...inspected.source, currentCandidateHistory: history, currentStartup: { status: "not_observed" } });
    const helpers = createSyntheticHostRecovery({ root: host.source_session_root, startMode: "descriptor_normal_lifecycle" });
    historicalCatalogSource = validateHistoricalCatalogSource(host, history, inspected.baseline.server, helpers.stableServerMembers, inspected.baseline);
  }
  const guest = { schema_version: 1, kind: existingGuest ? "mainline_existing_u104_personal_guest_preparation"
    : "mainline_fresh_personal_guest_preparation", preparation_only: true,
    program_root: options.guestCandidate, build_id: options.buildId, manifest_sha256: options.manifestSha256, expected_version: expected.expectedVersion,
    data_root: guestSourceData, profile_root: existingGuest ? U104_GUEST_SOURCE.profile : resolve(output, "guest-webview"),
    origin: existingGuest ? "existing_u104_normal_identity" : "not_created_no_identity_or_membership",
    mode: "personal", identity: existingGuest?.identity ?? null, ...(existingGuest ? { source: existingGuest } : {}),
    server_initialization_required: false,
    target_locator: currentCycle?.direct_latest_normal ? null : targetLocator(inspected.baseline),
    ...(currentCycle?.direct_latest_normal ? { routing: "signed_invitation_candidates" } : {}),
    target_server_id: inspected.baseline.server.server_id, target_workspace_id: inspected.baseline.server.workspace_id,
    actual_tcp_route: null, model_requests_authorized: 0 };
  const report = { schema_version: 1, kind: "mainline_existing_host_two_client_preparation", status: "prepared_only_not_executed",
    runtime_ready: false, execution_authorized: false, root: output, source: inspected.summary, programs,
    guest_source: options.guestSource ?? "fresh",
    ...(host.catalog_transition ? { catalog_transition: structuredClone(host.catalog_transition) } : {}),
    ...(currentProfile ? { current_candidate_profile: structuredClone(currentProfile),
      historical_catalog_source: historicalCatalogSource, current_startup: { status: "not_observed" } } : {}),
    ...(currentCycle ? { current_candidate_cycle: structuredClone(currentCycle) } : {}),
    host_descriptor_path: resolve(output, "host.instance-descriptor.json"),
    guest_descriptor_path: resolve(output, "guest.instance-descriptor.json"),
    fresh_case_gate_changed: false, production_listener_boundary: "unchanged_0.0.0.0_not_loopback_only",
    remaining: ["Root approval of exact normal operations and bounds", "Fresh scoped cold and original Windows owner checks",
      "Host normal login and original material/listener restoration", existingGuest
        ? "Guest original normal login without device creation; Host account/member approval" : "Guest normal identity and Host account/member approval",
      "Current native version/Data/pin/member/model-route gates", "Real two-end wire route correlation before case mutations",
      "Strict existing-source case admission, original cases, normal exits, complete output and scoped cold"],
    app_starts: 0, authentication_attempts: 0, server_initializations: 0, secret_reads: 0, model_requests: 0 };
  return { host, guest, report };
}

export async function prepareDescriptors(options, ports = defaults) {
  const prepared = await preflightPreparation(options, ports);
  await ports.mkdir(prepared.report.root);
  for (const [path, value] of [[prepared.report.host_descriptor_path, prepared.host],
    [prepared.report.guest_descriptor_path, prepared.guest], [resolve(prepared.report.root, "preparation.json"), prepared.report]]) {
    await ports.writeFile(path, `${JSON.stringify(value, null, 2)}\n`, { flag: "wx" });
  }
  return prepared.report;
}

export function correlateWireRoute(host, guest, target, since, until, signedCandidates = null) {
  for (const exported of [host, guest]) need(exported?.schema_version === 1 && exported.enabled === true
    && exported.storage_error === null && exported.dropped_records === 0 && Array.isArray(exported.records)
    && exported.records.length <= exported.records_limit, "complete_native_wire_export_required");
  const wanted = signedCandidates ? null : new URL(target);
  if (wanted) need(wanted.protocol === "https:" && wanted.hostname === "127.0.0.2" && wanted.port
    && !wanted.username && !wanted.password, "original_loopback_target_required");
  const candidates = signedCandidates?.map((value) => new URL(value));
  if (candidates) need(candidates.length > 0 && candidates.every((value) => value.protocol === "https:" && value.port
    && isIP(value.hostname.replace(/^\[|\]$/gu, "")) && !value.username && !value.password && !value.search && !value.hash),
  "verified_numeric_signed_candidates_required");
  const rows = (exported, direction) => exported.records.filter((row) => row.direction === direction
    && row.stage === "session.request" && row.action === "conversation.directory" && row.effect === "read_only"
    && row.code === null && row.dispatch_started === true && row.timestamp_unix_ms >= since && row.timestamp_unix_ms <= until
    && /^[a-f0-9]{32}$/u.test(row.message_id) && /^[a-f0-9]{32}$/u.test(row.trace_id)
    && HEX.test(row.source_digest) && HEX.test(row.session_digest));
  const matches = [];
  for (const client of rows(guest, "client")) for (const server of rows(host, "server_host")) {
    if (client.message_id !== server.message_id || client.trace_id !== server.trace_id
      || client.source_digest !== server.source_digest || client.session_digest !== server.session_digest) continue;
    const destination = new URL(`https://${client.endpoint}`), source = new URL(`https://${server.endpoint}`);
    if (candidates ? !candidates.some((value) => value.origin === destination.origin)
      || !isIP(source.hostname.replace(/^\[|\]$/gu, "")) || !source.port || source.port === destination.port
      : destination.origin !== wanted.origin || !/^127\.0\.0\.(?:[1-9]|[1-9]\d|1\d\d|2[0-4]\d|25[0-4])$/u.test(source.hostname)
        || source.hostname === destination.hostname || !source.port) continue;
    if (!server.connection_id) continue;
    matches.push({ message_id: client.message_id, wire_trace_id: client.trace_id, source_digest: client.source_digest,
      session_digest: client.session_digest, host_connection_id: server.connection_id,
      client_source: server.endpoint, host_target: client.endpoint });
  }
  const unique = [...new Map(matches.map((value) => [JSON.stringify(value), value])).values()];
  need(unique.length === 1, "unique_real_two_end_route_required");
  return { ...unique[0], ipc_trace_correlation_claimed: false, production_listener: "0.0.0.0",
    ...(candidates ? { routing: "signed_invitation_candidates", actual_target_in_signed_candidates: true,
      distinct_ip_addresses_required: false } : {}) };
}

export function signedNumericHostCandidates(control, handoff) {
  need(control.invitation_code === handoff.server_snapshot?.invitation_code && control.invitation_code.startsWith("yichen1."), "original_signed_invitation_required");
  const decoded = JSON.parse(Buffer.from(control.invitation_code.slice(8), "base64url").toString("utf8"));
  const license = decoded.invitation?.server_license, claims = license?.claims;
  need(decoded.invitation?.kind === "server" && claims?.server_id === control.server_id && claims.workspace_id === control.workspace_id
    && claims.tls_certificate_sha256 === control.listener.tls_fingerprint && HEX.test(claims.server_public_key)
    && typeof license.signature === "string" && Array.isArray(claims.candidate_addresses), "signed_host_identity_tls_binding_required");
  return claims.candidate_addresses.filter((value) => {
    const url = new URL(value); return isIP(url.hostname.replace(/^\[|\]$/gu, "")) && url.protocol === "https:" && url.port
      && !url.username && !url.password && !url.search && !url.hash;
  });
}

async function nativeDebug(endpoint) {
  const page = (endpoint.peer.session ?? endpoint.peer).page;
  const raw = await page.evaluate(() => window.__TAURI_INTERNALS__.invoke("workspace_interconnect_debug_export"));
  need(typeof raw === "string" && Buffer.byteLength(raw) <= 2 * 1024 * 1024, "bounded_native_wire_export_required");
  return JSON.parse(raw);
}

function recordedCaseContext(context) {
  need(Array.isArray(context.caseFacts) && typeof context.persistFacts === "function", "original_mutation_journal_required");
  need([context.host, context.guest].every((endpoint) => Array.isArray(endpoint.peer?.record?.commands)), "original_native_journal_required");
  const original = context.invoke ?? nativeInvoke;
  return { ...context, invoke: async (peer, name, command, payload, options) => {
    need(!hasUnknown({ peers: [context.host.peer.record, context.guest.peer.record], dialogs: context.dialogs ?? [] })
      && !context.caseFacts.some((row) => row.outcome === "unknown"), "unknown_original_operation_preserved");
    if (payload.effect !== "mutation") {
      try { return await original(peer, name, command, payload, options); }
      catch (error) { if (error.semantic !== true || error.commandBindingValid !== true) error.unknown = true; throw error; }
    }
    const key = payload.idempotency_key;
    need(/^[a-f0-9]{32}$/u.test(key) && key === payload.arguments?.mutation_id, "original_mutation_key_required");
    const row = { workspace_id: payload.workspace_id, content_id: payload.content_id, action: payload.action,
      mutation_id: key, outcome: "unknown", dispatched: false };
    context.caseFacts.push(row);
    try { await context.persistFacts("original_mutation_admitted_before_dispatch"); }
    catch (error) { row.outcome = "no_effect_before_dispatch"; throw error; }
    row.dispatched = true;
    try { const result = await original(peer, name, command, payload, options); row.outcome = "succeeded"; return result; }
    catch (error) {
      row.outcome = error.semantic === true && error.commandBindingValid === true ? "failed" : "unknown";
      if (row.outcome === "unknown") error.unknown = true;
      throw error;
    }
    finally {
      try { await context.persistFacts("original_mutation_observed_no_replay"); }
      catch (error) { row.outcome = "unknown"; error.unknown = true; throw error; }
    }
  } };
}

function currentU104Cold(context) {
  const observed = context.guestPreflight, cold = observed?.cold, prepared = context.preparation;
  const started = Number((BigInt(context.processObservations.guest.creation_ticks_utc) - 621355968000000000n) / 10000n);
  need(Number.isSafeInteger(observed?.observed_at_unix_ms) && observed.observed_at_unix_ms <= started
    && started - observed.observed_at_unix_ms <= 30_000 && cold?.schema_version === 1
    && cold.provider === "win32_toolhelp_readonly_v1" && same(cold.installation_root, prepared.guest.program_root)
    && same(cold.data_root, U104_GUEST_SOURCE.data) && cold.inventory_complete === true && cold.scope_classification_complete === true
    && Array.isArray(cold.processes) && cold.processes.length === 0
    && Array.isArray(cold.unresolved_relevant_processes) && cold.unresolved_relevant_processes.length === 0
    && cold.writer_lock?.exists === true && cold.writer_lock.exclusive_read_open === true && cold.writer_lock.bytes_read === 0
    && cold.postmaster_pid_exists === false && Array.isArray(cold.owned_webview_roots) && cold.owned_webview_roots.length === 1
    && same(prepared.guest.profile_root, U104_GUEST_SOURCE.profile) && same(cold.owned_webview_roots[0], U104_GUEST_SOURCE.profile),
  "current_u104_guest_cold_required");
}

export const CURRENT_RETAINED_GUEST_REPORT = resolve(WORKSPACE, ".validation/mainline-winwin-existing-20261031-a03-cycle02/supplemental-current-session.report.json");
export async function inspectCurrentRetainedGuest() {
  const source = await publicJson(CURRENT_RETAINED_GUEST_REPORT, 16 * 1024 * 1024), guest = source.peers?.find((row) => row.label === "guest");
  need(source.failure?.code === "workspace.join_request_invalid" && !source.registration && source.dialogs?.length === 0
    && source.case_facts?.length === 0 && guest?.process?.pid === 30412
    && same(guest.process.executable, resolve(MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03.guest_program_root, "yichen.exe"))
    && guest.identity?.phase === "authenticated" && guest.identity.session_kind === "formal_device"
    && guest.identity.device_id === "738d1c7d47f629b8111a8444c95487e2"
    && guest.commands.filter((row) => row.command === "identity.login" && row.outcome === "succeeded" && row.stage === "completed").length === 1
    && guest.commands.some((row) => row.command === "workspace.interconnect.server_join_prepare" && row.code === "workspace.join_request_invalid" && row.outcome === "rejected")
    && !guest.commands.some((row) => row.command === "workspace.server_account.register" || row.command === "desktop.exit_confirm"),
  "exact_retained_guest_no_business_or_exit_required");
  return { source_report_path: CURRENT_RETAINED_GUEST_REPORT, original_process: guest.process,
    identity: guest.identity, preflight: source.guest_preflight,
    original_login_provenance: "normal_login_success_then_device_created_false_assertion_precedes_persisted_identity",
    original_local_prepare_refusal_preserved: source.failure, original_exit_plan_refusal_preserved: source.guest_exit_failure };
}

export function validateRetainedHybridClientMode(mode, ownServer, retained, process, dataRoot) {
  need(retained?.source_report_path === CURRENT_RETAINED_GUEST_REPORT && retained.original_process?.pid === 30412
    && process?.pid === 30412 && same(process.executable, retained.original_process.executable)
    && same(dataRoot, U104_GUEST_SOURCE.data) && retained.identity?.device_id === "738d1c7d47f629b8111a8444c95487e2"
    && mode?.mode === "hybrid" && mode.revision === 1 && mode.capability_policy?.workspace_client === true
    && mode.capability_policy.personal_workspace === true && mode.capability_policy.personal_beichen === true
    && ownServer?.initialized === false && ownServer.server_id == null && ownServer.workspace_id == null
    && ownServer.listener?.enabled === false && ownServer.listener.state === "stopped",
  "exact_retained_hybrid_client_without_own_server_required");
  return { kind: "retained_guest_actual_runtime_mode", mode: "hybrid", revision: 1, workspace_client: true,
    personal_workspace: true, own_server_initialized: false, own_listener_enabled: false, configuration_modified: false };
}

export function validateCurrentHostSyntheticHumanRoute(catalog, settings) {
  need(Array.isArray(catalog?.channels) && catalog.channels.length === 19, "exact_legacy_host_channel_catalog_required");
  const enabled = catalog.channels.filter((row) => row.enabled !== false);
  need(enabled.length === 1 && enabled[0].enabled === true, "unexpected_enabled_model_route_refused");
  const channel = enabled[0], endpoint = new URL(channel.base_url);
  need(channel.channel_id === "synthetic_unified_05b9814e41e76b2a" && channel.provider_id === "synthetic_pdi"
    && channel.adapter === "openai" && channel.channel_role === "chat" && channel.auth_kind === "bearer"
    && channel.models?.length === 1 && channel.models[0].model_id === "synthetic-pdi-transport"
    && JSON.stringify(channel.models[0].operations) === '["chat"]'
    && ["http:", "https:"].includes(endpoint.protocol) && ["127.0.0.1", "localhost", "[::1]"].includes(endpoint.hostname)
    && !endpoint.username && !endpoint.password && !endpoint.search && !endpoint.hash,
  "exact_legacy_synthetic_loopback_route_required");
  need(settings?.revision === 1 && settings.join_connected_servers === true && settings.group_require_trigger === true
    && Array.isArray(settings.group_regex_triggers) && settings.group_regex_triggers.length === 0,
  "human_public_message_no_trigger_policy_required");
  return { kind: "exact_existing_A03_cycle02_human_only_no_model_dispatch", enabled_legacy_synthetic_routes: 1,
    other_channels_disabled: 18, synthetic_endpoint_is_loopback: true, group_require_trigger: true, regex_count: 0,
    join_connected_servers: true, runner_model_tasks: 0, configuration_modified: false };
}

export async function assertCurrentHostSyntheticHumanRoutes(context, peer) {
  const p = MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A03, d = context.preparation?.host;
  const cycle = validateCurrentCandidateCycle(p.kind, d?.current_candidate_cycle);
  need(d?.current_candidate_profile?.kind === p.kind
    && [MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02, MAINLINE_CURRENT_STAGED_FINAL_CYCLE].includes(cycle)
    && same(d.candidate, p.host_program_root) && isAbsolute(d.candidate) && d.build_id === p.build_id
    && same(d.source_session_root, p.source_session_root), "fixed_current_host_route_exception_only");
  const original = context.hostLifecycle?.handoff?.original_process;
  need((cycle.direct_latest_normal ? Number.isSafeInteger(original?.pid) && /^[0-9]+$/u.test(original.creation_ticks_utc)
    : original?.pid === 58072 && original.creation_ticks_utc === "639290467485896927")
    && same(original.executable, resolve(p.host_program_root, "yichen.exe")), "exact_current_live_host_required");
  assert.deepEqual(await findOwnedProcess(original.executable), original, "Exact original live Host required");
  const call = context.call ?? context.invoke ?? nativeInvoke;
  const embed = await call(peer, "beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false });
  const url = new URL(embed.url), token = new URLSearchParams(url.hash.slice(1)).get("access_token");
  need(url.protocol === "http:" && url.hostname === "127.0.0.1" && !url.username && !url.password && token,
    "normal_loopback_frontend_grant_required");
  const get = async (path) => {
    const response = await fetch(new URL(path, url.origin), { headers: { "X-Yichen-Embed-Token": token }, signal: AbortSignal.timeout(30000) });
    need(response.ok, "current_host_readonly_model_policy_unavailable"); return response.json();
  };
  const catalog = await get("/api/llm/channels"), settings = await get("/api/framework/settings");
  const result = validateCurrentHostSyntheticHumanRoute(catalog, settings);
  peer.record.model_routes = result;
  return result;
}

// The execution owner supplies inspectDescriptorCycle's full evidence, never an admission flag or replacement gate.
export function validateAuthenticatedConversationMember(control, endpoint, self) {
  // Conversation member IDs are 32-digit aliases; the owner's business account ID is distinct.
  const members = control.members.filter((row) => row.member_id === endpoint.memberId);
  need(members.length === 1 && self.is_self === true && self.member_id === endpoint.memberId,
    "original_authenticated_member_required");
  const member = members[0];
  need(member.status === "active" && member.role === (endpoint.localHost ? "owner" : "member")
    && member.primary_role_id === self.role_id, "ordinary_guest_and_original_owner_required");
  return { member_id: member.member_id, role: member.role, primary_role_id: member.primary_role_id };
}

export async function assertExistingHostCaseContext(context) {
  const since = Date.now(), prepared = context.preparation, cycle = context.hostLifecycle;
  need(same(context.workspace, WORKSPACE) && prepared?.report?.status === "prepared_only_not_executed" && prepared.report.runtime_ready === false
    && cycle?.evidence && !cycle.evidence.descriptor.adoption && !cycle.evidence.descriptor.abnormal_predecessor,
  "prepared_current_normal_host_required");
  assert.deepEqual(cycle.evidence.descriptor, prepared.host);
  need(same(cycle.evidence.descriptorPath, prepared.report.host_descriptor_path)
    && same(prepared.host.baseline_path, REVIEWED_SOURCE.capture) && same(prepared.host.previous_exit_path, REVIEWED_SOURCE.previousExit)
    && same(resolve(prepared.host.source_session_root, "host-data"), REVIEWED_SOURCE.data), "reviewed_current_host_source_required");
  if (context.supplementalObservation) {
    need(context.businessLane === "media_only" && prepared.host.current_candidate_cycle?.direct_latest_normal === true,
      "exact_staged_media_observation_required");
    const currentLifecycle = await import("../../.validation/pdi-20261017/host-lifecycle.mjs?staged-media-observation=1");
    currentLifecycle.validateDescriptorCycle(cycle.root, cycle.handoff, cycle.report, cycle.evidence, context.supplementalObservation);
    for (const [label, prefix] of [["host", "host"], ["guest", "guest"]]) {
      assert.equal(context.processObservations[label].pid, context.supplementalObservation[`${prefix}_pid`]);
      assert.equal(context.processObservations[label].creation_ticks_utc, context.supplementalObservation[`${prefix}_creation_ticks_utc`]);
    }
  } else validateDescriptorCycle(cycle.root, cycle.handoff, cycle.report, cycle.evidence);
  need(!cycle.handoff.read_only_adoption && !cycle.handoff.read_only_abnormal_reconciliation
    && (Date.parse(cycle.handoff.test_control_deadline) > since || context.supplementalObservation), "current_business_window_required");
  const fixtureRoot = await assertSyntheticCaseRoot(context.workspace, context.fixtureRoot);
  need(same(fixtureRoot, prepared.report.root) && context.host.localHost === true && context.guest.localHost === false,
    "exact_prepared_case_root_required");
  const existingGuest = prepared.guest.origin === "existing_u104_normal_identity";
  if (existingGuest) {
    assert.deepEqual(prepared.guest.source, await inspectU104GuestSource(context.workspace));
    let loggedIn;
    if (prepared.host.current_candidate_cycle?.direct_latest_normal) {
      const retained = await inspectCurrentRetainedGuest();
      assert.deepEqual(context.guestContinuation, retained);
      need(context.processObservations.guest.pid === retained.original_process.pid, "same_original_retained_guest_required");
      loggedIn = scopeOf(retained.identity);
      assert.deepEqual(context.guestPreflight, retained.preflight);
    } else {
      need(context.guestLoginResult?.device_created === false, "u104_login_must_not_create_device");
      loggedIn = scopeOf(context.guestLoginResult.status);
    }
    for (const key of ["person_id", "personal_workspace_id"]) assert.equal(loggedIn[key], prepared.guest.source.identity[key]);
    for (const key of ["person_id", "device_id", "personal_workspace_id"]) assert.equal(loggedIn[key], context.guest.identity[key]);
    currentU104Cold(context);
  } else need(prepared.guest.origin === "not_created_no_identity_or_membership", "explicit_guest_source_required");
  need(same(prepared.guest.data_root, existingGuest ? U104_GUEST_SOURCE.data : resolve(fixtureRoot, "guest-data"))
    && prepared.guest.build_id === prepared.host.build_id && prepared.guest.manifest_sha256 === prepared.host.manifest_sha256
    && !overlaps(prepared.host.candidate, prepared.guest.program_root)
    && (prepared.host.current_candidate_cycle?.direct_latest_normal
      ? prepared.guest.target_locator === null && prepared.guest.routing === "signed_invitation_candidates"
      : prepared.guest.target_locator === targetLocator(cycle.report.restored)), "prepared_personal_guest_binding_required");
  const observations = context.processObservations;
  need(Number.isSafeInteger(observations?.observed_at_unix_ms) && observations.observed_at_unix_ms <= since
    && since - observations.observed_at_unix_ms <= 30_000, "fresh_original_process_observations_required");
  const caseContext = recordedCaseContext(context), call = caseContext.invoke;
  const identities = [];
  for (const [label, endpoint, descriptor, data] of [["host", context.host, prepared.host, REVIEWED_SOURCE.data],
    ["guest", context.guest, prepared.guest, prepared.guest.data_root]]) {
    need((endpoint.peer.session ?? endpoint.peer).page.url() === "http://tauri.localhost/", "original_native_page_required");
    need(same(endpoint.dataRoot, data) && same(await realpath(endpoint.dataRoot), data), "exact_case_data_required");
    await ordinaryPath(endpoint.dataRoot, "directory");
    if (label === "guest") need((existingGuest || inside(fixtureRoot, data)) && descriptor.mode === "personal"
      && descriptor.server_initialization_required === false, "normal_personal_guest_required");
    const program = descriptor.candidate ?? descriptor.program_root, process = observations[label];
    need(Number.isSafeInteger(process?.pid) && process.pid > 0 && same(process.executable, resolve(program, "yichen.exe"))
      && /^[0-9]+$/u.test(process.creation_ticks_utc), "exact_native_process_required");
    if (label === "host") for (const key of ["pid", "creation_ticks_utc"]) assert.equal(process[key], cycle.report.original_process[key]);
    const status = await call(endpoint.peer, "identity_auth_status", "identity.auth_status", {});
    scopeOf(status);
    for (const key of ["person_id", "device_id", "personal_workspace_id"]) assert.equal(status[key], endpoint.identity[key]);
    if (label === "host") for (const key of ["person_id", "device_id", "personal_workspace_id"]) assert.equal(status[key], prepared.host.identity[key]);
    identities.push(status);
    const location = await call(endpoint.peer, "desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
    need(location.pending === null && location.release?.build_id === descriptor.build_id && same(location.program_root, program)
      && same(location.installation_root, program) && same(location.data_root, data), "native_program_data_binding_required");
    need(Array.isArray(endpoint.peer.record?.commands), "original_native_journal_required");
    if (label === "host" && [MAINLINE_CURRENT_CANDIDATE_CYCLE_20261031_A03_02.kind, MAINLINE_CURRENT_STAGED_FINAL_CYCLE.kind]
      .includes(prepared.host.current_candidate_cycle?.kind))
      await assertCurrentHostSyntheticHumanRoutes({ ...context, call }, endpoint.peer);
    else await assertNoEnabledModelRoutes({ call }, endpoint.peer);
  }
  need(observations.host.pid !== observations.guest.pid, "two_original_processes_required");
  for (const key of ["person_id", "device_id", "personal_workspace_id"]) assert.notEqual(identities[0][key], identities[1][key]);
  const mode = await call(context.guest.peer, "runtime_mode_status", "runtime.mode_status", {});
  let actualGuestMode;
  if (prepared.host.current_candidate_cycle?.direct_latest_normal) {
    const ownServer = await call(context.guest.peer, "server_control_snapshot", "server.control.snapshot", {});
    actualGuestMode = validateRetainedHybridClientMode(mode, ownServer, context.guestContinuation, observations.guest, context.guest.dataRoot);
    context.guest.peer.record.actual_runtime_mode = actualGuestMode;
  } else need(mode.mode === "personal" && mode.capability_policy?.workspace_client === true
    && mode.capability_policy.circle_service === false, "guest_must_remain_personal");
  const control = await call(context.host.peer, "server_control_snapshot", "server.control.snapshot", {});
  need(control.initialized === true && !control.stale && control.server_id === cycle.report.restored.server.server_id
    && control.workspace_id === context.workspaceId && control.workspace_id === cycle.report.restored.server.workspace_id
    && control.listener.enabled === true && control.listener.state === "listening"
    && control.listener.tls_fingerprint === cycle.report.restored.server.listener.tls_fingerprint, "original_host_listener_required");
  for (const endpoint of [context.host, context.guest]) {
    const result = await call(endpoint.peer, endpoint.localHost ? "server_local_capability_invoke" : "workspace_remote_capability_invoke",
      endpoint.localHost ? "server.local_capability.invoke" : "workspace.remote_capability.invoke", {
        workspace_id: context.workspaceId, content_id: "server.conversation", action: "conversation.directory", effect: "read_only",
        arguments: { after_member_id: null, limit: 100 } });
    const selves = result.data.directory.members.filter((member) => member.is_self);
    need(selves.length === 1 && selves[0].member_id === endpoint.memberId, "original_authenticated_member_required");
    validateAuthenticatedConversationMember(control, endpoint, selves[0]);
  }
  const route = correlateWireRoute(await nativeDebug(context.host), await nativeDebug(context.guest),
    prepared.guest.target_locator, since, Date.now(), prepared.host.current_candidate_cycle?.direct_latest_normal
      ? signedNumericHostCandidates(control, cycle.handoff) : null);
  return { fixtureRoot, source_mode: "existing_host_personal_guest", original_host_process: observations.host,
    original_guest_process: observations.guest, real_tcp_route: route, model_requests: 0,
    ...(actualGuestMode ? { actual_guest_runtime_mode: actualGuestMode } : {}),
    caseContext };
}

export async function runExistingHostNativeCases(context) {
  const { caseContext: qualified, ...admission } = await assertExistingHostCaseContext(context);
  const invoke = async (endpoint, action, args, mutation = false) => {
    const key = mutation ? randomBytes(16).toString("hex") : null;
    const result = await qualified.invoke(endpoint.peer,
      endpoint.localHost ? "server_local_capability_invoke" : "workspace_remote_capability_invoke",
      endpoint.localHost ? "server.local_capability.invoke" : "workspace.remote_capability.invoke", {
        workspace_id: context.workspaceId, content_id: "server.conversation", action, effect: mutation ? "mutation" : "read_only",
        arguments: key ? { ...args, mutation_id: key } : args, ...(key ? { idempotency_key: key } : {}) });
    return result.data;
  };
  const refused = async (operation, codes) => {
    try { await operation(); }
    catch (error) {
      if (error.semantic === true && error.commandBindingValid === true
        && codes.some((code) => error.message.endsWith(code))) return;
      throw error;
    }
    need(false, "expected_native_group_refusal_missing");
  };
  const create = async () => (await invoke(context.guest, "conversation.group_create", {
    display_name: `WINWIN_${randomBytes(4).toString("hex")}`, member_ids: [context.host.memberId] }, true)).result;
  const group = await create();
  need(group.creator_member_id === context.guest.memberId && group.member_count === 2, "native_group_creator_required");
  const members = (await invoke(context.guest, "conversation.thread_members", {
    thread_id: group.thread_id, after_member_id: null, limit: 100 })).member_page;
  need(members.kind === "group", "original_group_members_required");
  assert.deepEqual(members.members.map((row) => row.member_id).sort(), [context.host.memberId, context.guest.memberId].sort());
  const sent = (await invoke(context.guest, "conversation.message_send", { target: { kind: "group", thread_id: group.thread_id },
    reply_to_message_id: null, body_text: "WINWIN normal group body" }, true)).result;
  const history = (await invoke(context.host, "conversation.messages_list", {
    thread_id: group.thread_id, before_thread_sequence: null, limit: 50 })).message_page;
  need(sent.message.author_member_id === context.guest.memberId && sent.thread.thread_id === group.thread_id
    && history.messages.some((row) => row.message_id === sent.message.message_id && row.body_text === sent.message.body_text),
  "original_group_message_required");
  await refused(() => invoke(context.host, "conversation.group_dissolve", { thread_id: group.thread_id }, true), ["remote.capability_forbidden"]);
  await refused(() => invoke(context.guest, "conversation.group_manage_list", { after_thread_id: null, limit: 50 }),
    ["remote.capability_forbidden", "remote.capability_operation_unsupported"]);
  const dissolved = await invoke(context.guest, "conversation.group_dissolve", { thread_id: group.thread_id }, true);
  need(dissolved.result.thread_id === group.thread_id, "original_group_dissolve_required");
  const managed = await create();
  const management = (await invoke(context.host, "conversation.group_manage_list", { after_thread_id: null, limit: 100 })).group_page;
  need(management.groups.some((row) => row.thread_id === managed.thread_id), "original_managed_group_required");
  const managedResult = await invoke(context.host, "conversation.group_manage_dissolve", { thread_id: managed.thread_id }, true);
  need(managedResult.result.thread_id === managed.thread_id, "original_managed_dissolve_required");
  const publicMessage = (await invoke(context.guest, "conversation.message_send", {
    target: { kind: "public_room" }, reply_to_message_id: null, body_text: "WINWIN public room body" }, true)).result;
  await refused(() => invoke(context.host, "conversation.group_manage_dissolve", { thread_id: publicMessage.thread.thread_id }, true),
    ["remote.capability_forbidden", "remote.capability_target_not_found"]);
  const local = await readPublishedRoom(qualified, context.host), remote = await readPublishedRoom(qualified, context.guest);
  assert.deepEqual(remote, local);
  need(local.source.owner_person_id === context.preparation.host.identity.person_id && local.source.personal_workspace_id !== context.guest.identity.personal_workspace_id,
    "original_published_room_required");
  return { status: "passed_native_subset_only", admission, group_thread_id: group.thread_id, managed_group_thread_id: managed.thread_id,
    group_message_id: sent.message.message_id, public_message_id: publicMessage.message.message_id, pixel_source: local.source, pixel_byte_length: local.byte_length,
    limitations: ["No media picker/save, real or controlled AI run, pixel edit, actual twenty-minute disconnect, cold reopen or final exits were executed by this subset."] };
}


export async function main(args = process.argv.slice(2)) {
  const options = parseArguments(args);
  const result = options.mode === "inspect-source" ? (await inspectReviewedSource(options.workspace)).summary
    : await prepareDescriptors(options);
  console.log(JSON.stringify(result, null, 2));
  return result;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  main().catch((error) => {
    const message = typeof error.message === "string" ? error.message : "";
    console.error(JSON.stringify({ status: "not_admitted_no_execution", code:
      /^(?:mainline_existing_host|host_lifecycle|r16)\.[a-z_]+$/u.test(message)
        ? message : "mainline_existing_host.preparation_failed", runtime_ready: false }));
    process.exitCode = 2;
  });
}
