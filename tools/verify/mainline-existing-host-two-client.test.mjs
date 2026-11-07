import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { createRequire, syncBuiltinESMExports } from "node:module";
import { resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const childProcess = require("node:child_process");
const net = require("node:net");
const fs = require("node:fs");
const fsPromises = require("node:fs/promises");
const attempts = [];
const replacements = [];
const sourceDescriptor = new URL("../../.validation/pdi-20261017/unified-20261020/windows-ui-a18-final-20261026-r01/instance-descriptor.json", import.meta.url);
const original = JSON.parse((await readFile(sourceDescriptor, "utf8")).replace(/^\uFEFF/u, ""));
const credentialPath = resolve(original.credentials_path).toLowerCase();
const dataPath = resolve(original.source_session_root, "host-data").toLowerCase();
const protectedDataPaths = [dataPath];
function prohibit(object, name) {
  replacements.push([object, name, object[name]]);
  object[name] = () => { attempts.push(name); throw new Error(`Forbidden side effect: ${name}`); };
}
function protectSourceBytes(object, name) {
  const originalMethod = object[name];
  replacements.push([object, name, originalMethod]);
  object[name] = (path, ...args) => {
    const value = path instanceof URL ? fileURLToPath(path) : path;
    const key = typeof value === "string" ? resolve(value).toLowerCase() : "";
    if (key === credentialPath || protectedDataPaths.some((data) => key === data || key.startsWith(`${data}${sep}`))) {
      attempts.push("credential_or_Data_bytes"); throw new Error("Historical preflight must not read credential or Data bytes");
    }
    return originalMethod(path, ...args);
  };
}

let api, historical, u104Source, lifecycle, closedCatalogStartup, migrationDescriptor, stableMembers,
  currentDescriptor, currentCandidateHistory;
try {
  for (const name of ["spawn", "exec", "execFile", "fork", "spawnSync", "execSync", "execFileSync"])
    prohibit(childProcess, name);
  prohibit(net.Server.prototype, "listen");
  for (const name of ["writeFileSync", "appendFileSync", "mkdirSync", "createWriteStream"]) prohibit(fs, name);
  for (const name of ["writeFile", "appendFile", "mkdir"]) prohibit(fsPromises, name);
  for (const name of ["readFileSync", "createReadStream"]) protectSourceBytes(fs, name);
  protectSourceBytes(fsPromises, "readFile");
  syncBuiltinESMExports();
  api = await import("./mainline-existing-host-two-client.mjs");
  protectedDataPaths.push(resolve(api.U104_GUEST_SOURCE.data).toLowerCase());
  historical = await api.inspectReviewedSource();
  u104Source = await api.inspectU104GuestSource();
  lifecycle = await import("../../.validation/pdi-20261017/host-lifecycle.mjs");
  const failed = JSON.parse(await readFile(resolve("I:/yichen/.validation/mainline-winwin-existing-20261030-a01/host.instance-descriptor.json"), "utf8"));
  migrationDescriptor = lifecycle.validateDescriptor({ ...failed, catalog_transition: structuredClone(lifecycle.MAINLINE_CATALOG_TRANSITION) });
  closedCatalogStartup = await lifecycle.readClosedCatalogStartupEvidence(migrationDescriptor);
  stableMembers = (await import("../../.validation/pdi-20261017/existing-synthetic-host-recovery.mjs"))
    .createSyntheticHostRecovery({ root: migrationDescriptor.source_session_root, startMode: "descriptor_normal_lifecycle" }).stableServerMembers;
  lifecycle.validateSource(migrationDescriptor, { ...historical.source, closedCatalogStartup });
  const p = lifecycle.MAINLINE_CURRENT_CANDIDATE_PROFILE;
  currentDescriptor = lifecycle.validateDescriptor({ ...historical.descriptor, candidate: p.host_program_root,
    build_id: p.build_id, manifest_sha256: p.manifest_sha256, expected_version: p.expected_version,
    window_id: "mainline-winwin-existing-host", current_candidate_profile: structuredClone(p) });
  currentCandidateHistory = await lifecycle.readCurrentCandidateSourceEvidence(currentDescriptor);
  lifecycle.validateSource(currentDescriptor, { ...historical.source, currentCandidateHistory,
    currentStartup: { status: "not_observed" } });
} finally {
  for (const [object, name, value] of replacements.reverse()) object[name] = value;
  syncBuiltinESMExports();
}

const WORKSPACE = resolve("I:/yichen");
const options = () => ({ mode: "prepare", workspace: WORKSPACE,
  hostCandidate: resolve(WORKSPACE, "build/mainline-existing-host-unit-program"),
  guestCandidate: resolve(WORKSPACE, ".validation/mainline-existing-host-unit-guest/installation"),
  outputRoot: resolve(WORKSPACE, ".validation/mainline-existing-host-unit-output"),
  buildId: "a".repeat(64), manifestSha256: "b".repeat(64) });
const currentOptions = (p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE) => {
  return { ...options(), hostCandidate: p.host_program_root, guestCandidate: p.guest_program_root,
    outputRoot: resolve(p.descriptor_path, ".."), buildId: p.build_id, manifestSha256: p.manifest_sha256,
    expectedVersion: p.expected_version, guestSource: "u104", reviewedProfile: p.kind };
};
const argv = () => {
  const value = options();
  return ["--prepare", "--workspace", WORKSPACE, "--host-candidate", value.hostCandidate,
    "--guest-candidate", value.guestCandidate, "--output-root", value.outputRoot,
    "--expected-build-id", value.buildId, "--expected-manifest-sha256", value.manifestSha256];
};
function mockPorts(p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE) {
  const calls = [];
  const ports = {
    ordinaryPath: async (...args) => { calls.push(["ordinary", ...args]); },
    lstat: async (path) => { calls.push(["absent", path]); throw Object.assign(new Error(), { code: "ENOENT" }); },
    inspectSource: async () => { calls.push(["source"]); return historical; },
    inspectGuestSource: async () => { calls.push(["guest-source"]); return u104Source; },
    readClosedCatalogStartupEvidence: async () => { calls.push(["closed-catalog-source"]); return structuredClone(closedCatalogStartup); },
    readCurrentCandidateSourceEvidence: async () => { calls.push(["current-candidate-history"]); return structuredClone(currentCandidateHistory); },
    readInstallReceipt: async (path) => {
      calls.push(["install-receipt", path]);
      return { schema_version: 1, status: "installed", build_id: p.build_id, manifest_sha256: p.manifest_sha256,
        version: p.expected_version, target_root: `\\\\?\\${path === p.host_install_receipt_path ? p.host_program_root : p.guest_program_root}`,
        program_file_count: 43768, data_created: false, application_started: false, overwrote_existing: false };
    },
    inspectCandidate: async ({ candidate }, expected) => {
      calls.push(["program", candidate, structuredClone(expected)]);
      return { program_root: candidate, build_id: expected.buildId, manifest_sha256: expected.manifestSha256 };
    },
    mkdir: async (path) => { calls.push(["mkdir", path]); },
    writeFile: async (path, bytes, flags) => { calls.push(["write", path, JSON.parse(bytes), flags]); },
  };
  return { calls, ports };
}
const inspectMemory = (source = historical.source, descriptor = original) => api.inspectReviewedSource(WORKSPACE, {
  readDescriptor: async (path) => {
    assert.equal(path, api.REVIEWED_SOURCE.descriptor);
    return structuredClone(descriptor);
  },
  readEvidence: async (view) => {
    assert.equal(view.previous_exit_path, api.REVIEWED_SOURCE.previousExit);
    assert.equal(view.baseline_path, api.REVIEWED_SOURCE.capture);
    return source;
  },
});

test("imports and the real reviewed historical source preflight have no launch, listen, write or credential read path", () => {
  assert.deepEqual(attempts, []);
  assert.equal(historical.summary.status, "historical_source_admitted_only");
  for (const field of ["runtime_ready", "current_cold_observed", "current_authentication_observed",
    "current_material_load_observed", "actual_tcp_route_observed"]) assert.equal(historical.summary[field], false);
  assert.equal(historical.summary.secret_reads, 0);
});

test("only explicit source inspection or descriptor preparation is exposed, never execution or arbitrary adoption", () => {
  assert.deepEqual(api.parseArguments(["--inspect-source", "--workspace", WORKSPACE]), { mode: "inspect-source", workspace: WORKSPACE });
  assert.deepEqual(api.parseArguments(argv()), options());
  for (const flag of ["--execute", "--execute-two-client", "--login", "--initialize-server", "--resume", "--host-data", "--credentials"])
    assert.throws(() => api.parseArguments([...argv(), flag, "not-used"]), /unknown_argument/);
  assert.throws(() => api.parseArguments([...argv(), "--inspect-source"]), /one_preparation_mode/);
  assert.throws(() => api.parseArguments([...argv(), "--workspace", WORKSPACE]), /duplicate_argument/);
  assert.throws(() => api.parseArguments(["--inspect-source", "--workspace", WORKSPACE, "--output-root", "x"]), /no_preparation_inputs/);
  assert.throws(() => api.parseArguments(["--prepare", "--workspace", WORKSPACE]), /explicit_preparation_inputs/);
  const relative = argv(); relative[relative.indexOf("--host-candidate") + 1] = "build/not-absolute";
  assert.throws(() => api.parseArguments(relative), /absolute_program_roots/);
});

test("a new source view uses the real latest normal capture without rewriting or executing the historical adoption descriptor", async () => {
  assert.equal(original.adoption.mode, "read_only_receipt_reconciliation");
  const value = await inspectMemory();
  assert.equal(Object.hasOwn(value.descriptor, "adoption"), false);
  assert.equal(value.descriptor.source_session_root, original.source_session_root);
  assert.equal(value.descriptor.credentials_path, original.credentials_path);
  assert.deepEqual(value.descriptor.identity, original.identity);
  assert.equal(original.adoption.mode, "read_only_receipt_reconciliation");
  assert.equal(value.source.previousExit.state, "exited_normally");
  assert.equal(value.source.captured.kind, "descriptor_control_capture");
});

test("the reused source validators still reject changed owner, device, Data, capture, preceding exit or TLS", async () => {
  const changes = [
    (s) => { s.owner.identity.person_id = "0".repeat(64); },
    (s) => { s.previousHandoff.identity.device_id = "0".repeat(32); },
    (s) => { s.previousExit.data_root = resolve(WORKSPACE, "data"); },
    (s) => { s.captured.original_process.pid += 1; },
    (s) => { s.previousExit.process.exit.code = 1; },
    (s) => { s.captured.baseline.server.listener.tls_fingerprint = "0".repeat(64); },
  ];
  for (const change of changes) {
    const source = structuredClone(historical.source); change(source);
    await assert.rejects(inspectMemory(source));
  }
  const changed = structuredClone(original); changed.passphrase = "must-not-be-read";
  await assert.rejects(inspectMemory(historical.source, changed), /credential_reference_only/);
});

test("complete old output is required in addition to normal-exit metadata", async () => {
  for (const change of [
    (c) => { c.complete = false; }, (c) => { c.stdout.writer_finish = false; },
    (c) => { c.stderr.readable_end = false; }, (c) => { c.child_close.code = 1; },
    (c) => { c.missing_facts = ["writer_close"]; }, (c) => { c.pid += 1; },
  ]) {
    const source = structuredClone(historical.source); change(source.previousExit.child_completion);
    await assert.rejects(inspectMemory(source), /previous_output_incomplete/);
  }
});

test("mock preparation binds two current program payloads and a fresh Personal Guest, not a Guest server or fake route", async () => {
  const fixture = mockPorts();
  const value = await api.preflightPreparation(options(), fixture.ports);
  assert.equal(value.host.candidate, options().hostCandidate);
  assert.equal(value.host.build_id, options().buildId);
  assert.equal(value.host.manifest_sha256, options().manifestSha256);
  assert.equal(value.host.credentials_path, original.credentials_path);
  assert.deepEqual(value.host.identity, original.identity);
  assert.equal(value.guest.mode, "personal");
  assert.equal(value.guest.origin, "not_created_no_identity_or_membership");
  assert.equal(value.guest.identity, null);
  assert.equal(value.guest.server_initialization_required, false);
  assert.equal(value.guest.target_locator, "https://127.0.0.2:4990");
  assert.equal(value.guest.actual_tcp_route, null);
  assert.equal(Object.hasOwn(value.guest, "endpoint"), false);
  assert.equal(value.report.production_listener_boundary, "unchanged_0.0.0.0_not_loopback_only");
  assert.equal(value.report.runtime_ready, false);
  assert.equal(value.report.execution_authorized, false);
  assert.equal(value.report.fresh_case_gate_changed, false);
  assert.equal(fixture.calls.filter(([kind]) => kind === "program").length, 2);
  assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
});

test("reviewed catalog transition preserves the default exact gate and records only the five approved disabled removals", () => {
  const before = structuredClone(historical.baseline.server), snapshot = closedCatalogStartup.report.observations.at(-1).data;
  assert.throws(() => lifecycle.validateServerCatalogRestoration({}, snapshot, before, stableMembers), /server_identity_tls_or_permissions_changed/);
  const proof = lifecycle.validateServerCatalogRestoration(migrationDescriptor, snapshot, before, stableMembers);
  assert.deepEqual(proof.removed_content_ids, ["yichen.entry_wordbook", "yichen.inspiration_generator", "yichen.journal",
    "yichen.music_player", "yichen.video_player"]);
  assert.deepEqual(proof.before_content, before.content);
  assert.deepEqual(proof.after_content, snapshot.content);
  assert.match(proof.before_content_sha256, /^[a-f0-9]{64}$/);
  assert.match(proof.after_content_sha256, /^[a-f0-9]{64}$/);
  assert.equal(proof.all_other_stable_server_fields_equal, true);
  assert.deepEqual(before, historical.baseline.server);
});

test("only the exact new profile admits the five retained server modules after disabled Reader retirement", async () => {
  const p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01;
  const d = lifecycle.validateDescriptor({ ...structuredClone(currentDescriptor), candidate: p.host_program_root,
    build_id: p.build_id, manifest_sha256: p.manifest_sha256, expected_version: p.expected_version,
    current_candidate_profile: structuredClone(p) });
  const oldSnapshot = closedCatalogStartup.report.observations.at(-1).data, snapshot = structuredClone(oldSnapshot);
  snapshot.content = snapshot.content.filter((row) => row.content_id !== "yichen.reader");
  const proof = lifecycle.validateServerCatalogRestoration(d, snapshot, historical.baseline.server, stableMembers);
  assert.equal(proof.before_content.length, 11);
  assert.equal(proof.after_content.length, 5);
  assert.deepEqual(proof.removed_content_ids, ["yichen.entry_wordbook", "yichen.inspiration_generator", "yichen.journal",
    "yichen.music_player", "yichen.video_player", "yichen.reader"]);
  assert.deepEqual(proof.after_content.map((row) => row.content_id), ["server.beichen_chat", "server.conversation", "server.forum",
    "server.pixel_room", "server.repository"]);
  assert.equal(proof.all_other_stable_server_fields_equal, true);
  assert.match(proof.reason, /yichen\.reader.*retired/);
  assert.equal(lifecycle.validateServerCatalogRestoration(currentDescriptor, oldSnapshot, historical.baseline.server, stableMembers).after_content.length, 6);
  assert.throws(() => lifecycle.validateServerCatalogRestoration(d, oldSnapshot, historical.baseline.server, stableMembers), /reviewed_catalog_exact_counts/);
  assert.throws(() => lifecycle.validateServerCatalogRestoration(currentDescriptor, snapshot, historical.baseline.server, stableMembers), /reviewed_catalog_exact_counts/);
  const invalid = structuredClone(d); invalid.build_id = currentDescriptor.build_id;
  assert.throws(() => lifecycle.validateServerCatalogRestoration(invalid, snapshot, historical.baseline.server, stableMembers), /exact_current_candidate_profile/);
  for (const change of [
    (row) => { row.enabled = true; }, (row) => { row.kind = "module"; },
    (row) => { row.source_availability = "missing"; }, (row) => { row.allowed_role_ids.push("member"); },
    (row) => { row.display_name = "different"; }, (row) => { row.unreviewed = true; },
  ]) {
    const baseline = structuredClone(historical.baseline.server);
    change(baseline.content.find((row) => row.content_id === "yichen.reader"));
    assert.throws(() => lifecycle.validateServerCatalogRestoration(d, snapshot, baseline, stableMembers), /reviewed_catalog_removed_row_changed/);
  }
  for (const change of [
    (value) => { value.content.pop(); }, (value) => { value.content[0].content_id = "server.unreviewed"; },
    (value) => { value.content[0].allowed_role_ids.push("unreviewed_role"); }, (value) => { value.content.reverse(); },
    (value) => { value.listener.tls_fingerprint = "0".repeat(64); },
    (value) => { value.members[0].primary_role_id = "unexpected_changed_role"; }, (value) => { value.roles.pop(); },
    (value) => { value.policy_generation++; }, (value) => { value.server_id = "0".repeat(32); },
    (value) => { value.workspace_id = "0".repeat(32); },
  ]) {
    const changed = structuredClone(snapshot); change(changed);
    assert.notDeepEqual(changed, snapshot);
    assert.throws(() => lifecycle.validateServerCatalogRestoration(d, changed, historical.baseline.server, stableMembers));
  }
  const commands = [];
  const restored = await lifecycle.observeRestoration(d, historical.baseline, async (_name, command) => {
    commands.push(command);
    assert.ok(["server.control.snapshot", "workspace.interconnect.snapshot", "personal.device_trust.snapshot"].includes(command));
    return structuredClone(command === "server.control.snapshot" ? snapshot
      : command === "workspace.interconnect.snapshot" ? historical.baseline.personal : historical.baseline.trust);
  }, stableMembers, { now: () => 0, wait: async () => { throw new Error("Ready fixture must not wait or retry"); } });
  assert.deepEqual(commands, ["server.control.snapshot", "workspace.interconnect.snapshot", "personal.device_trust.snapshot"]);
  assert.deepEqual(restored.server_catalog_transition, proof);
  assert.equal(oldSnapshot.content.length, 6);
  assert.equal(historical.baseline.server.content.length, 11);
});

test("catalog migration still rejects enabled or changed removed rows, extra losses, retained permissions, members, policy and TLS", () => {
  const changedRemoved = [
    (row) => { row.enabled = true; }, (row) => { row.kind = "module"; },
    (row) => { row.source_availability = "missing"; }, (row) => { row.allowed_role_ids.push("member"); },
    (row) => { row.display_name = "different"; }, (row) => { row.unreviewed = true; },
  ];
  for (const change of changedRemoved) {
    const baseline = structuredClone(historical.baseline.server);
    change(baseline.content.find((row) => row.content_id === "yichen.inspiration_generator"));
    assert.throws(() => lifecycle.validateServerCatalogRestoration(migrationDescriptor,
      closedCatalogStartup.report.observations.at(-1).data, baseline, stableMembers), /removed_row_changed/);
  }
  const changes = [
    (s) => { s.content.pop(); }, (s) => { s.content.push(structuredClone(historical.baseline.server.content[6])); },
    (s) => { s.content[0].allowed_role_ids.pop(); }, (s) => { s.content[5].enabled = true; },
    (s) => { s.content[5].display_name = "different"; }, (s) => { s.content.reverse(); },
    (s) => { s.listener.tls_fingerprint = "0".repeat(64); }, (s) => { s.listener.listen_addresses.pop(); },
    (s) => { s.members[0].primary_role_id = "unexpected_changed_role"; }, (s) => { s.members.pop(); },
    (s) => { s.policy_generation++; }, (s) => { s.roles.pop(); },
    (s) => { s.registration_policy.allow_registration = !s.registration_policy.allow_registration; },
    (s) => { s.server_id = "0".repeat(32); }, (s) => { s.workspace_id = "0".repeat(32); },
  ];
  for (const change of changes) {
    const snapshot = structuredClone(closedCatalogStartup.report.observations.at(-1).data); change(snapshot);
    assert.notDeepEqual(snapshot, closedCatalogStartup.report.observations.at(-1).data, "negative fixture must actually change the source snapshot");
    assert.throws(() => lifecycle.validateServerCatalogRestoration(migrationDescriptor, snapshot, historical.baseline.server, stableMembers));
  }
  assert.throws(() => lifecycle.validateDescriptor({ ...migrationDescriptor,
    catalog_transition: { ...migrationDescriptor.catalog_transition, allow_enabled: true } }), /explicit_reviewed_catalog_transition/);
});

test("failed but normally closed catalog startup is separate lineage, never a successful previous capture or ready session", () => {
  const proof = lifecycle.validateClosedCatalogStartup(migrationDescriptor, closedCatalogStartup, historical.baseline.server, stableMembers);
  assert.equal(proof.normal_exit_and_complete_output, true);
  assert.equal(proof.no_ready_or_business, true);
  assert.deepEqual(proof.original_failure_preserved, closedCatalogStartup.report.failure);
  assert.equal(migrationDescriptor.previous_exit_path, api.REVIEWED_SOURCE.previousExit);
  assert.equal(migrationDescriptor.baseline_path, api.REVIEWED_SOURCE.capture);
  assert.throws(() => lifecycle.validatePreviousNormalExit(migrationDescriptor,
    { ...historical.source, previousExit: closedCatalogStartup.report }));
  assert.throws(() => lifecycle.requireNewProcessAfterSource({ creation_ticks_utc:
    (BigInt(closedCatalogStartup.report.original_process.creation_ticks_utc) - 1n).toString() },
  { ...historical.source, closedCatalogStartup }), /new_process_not_after_closed_predecessor/);
  const profiles = lifecycle.coldProfileRoots(migrationDescriptor, historical.source.previousExit);
  assert.equal(profiles.extraOwnedWebviews.length, 2);
  assert.ok(profiles.extraOwnedWebviews.includes(resolve(closedCatalogStartup.report.root, "host-webview")));
});

test("closed catalog lineage rejects unknown commands, incomplete exits, changed source and any ready or business claim", () => {
  const changes = [
    (s) => { s.report.failure = null; }, (s) => { s.report.failure.error = "different"; },
    (s) => { s.report.ready_at = "2026-10-30T00:00:00Z"; }, (s) => { s.report.business_or_recovery_passed = true; },
    (s) => { s.report.commands[5].outcome = "unknown"; }, (s) => { s.report.commands[5].command_binding_valid = false; },
    (s) => { s.report.commands[5].command = "workspace.remote_capability.invoke"; },
    (s) => { s.report.child_completion.stdout.writer_finish = false; }, (s) => { s.report.child_completion.child_close.code = 1; },
    (s) => { s.terminal.normal_exit_proven = false; }, (s) => { s.handoffExists = true; },
    (s) => { s.mailboxEntries.push("request.json"); }, (s) => { s.claim.root = historical.source.previousExit.root; },
    (s) => { s.instance.credentials_path = resolve(WORKSPACE, ".validation/wrong-reference"); },
    (s) => { s.report.data_root = api.U104_GUEST_SOURCE.data; },
    (s) => { s.report.observations.at(-1).data.listener.tls_fingerprint = "0".repeat(64); },
  ];
  for (const change of changes) {
    const source = structuredClone(closedCatalogStartup); change(source);
    assert.throws(() => lifecycle.validateClosedCatalogStartup(migrationDescriptor, source, historical.baseline.server, stableMembers));
  }
});

test("explicit reviewed-catalog preparation uses the real closed source without rewriting it or opening the fresh default", async () => {
  const fixture = mockPorts(), current = { ...options(), hostCandidate: migrationDescriptor.candidate,
    outputRoot: resolve(WORKSPACE, ".validation/mainline-winwin-existing-20261030-a02"),
    buildId: migrationDescriptor.build_id, manifestSha256: migrationDescriptor.manifest_sha256,
    expectedVersion: "0.0.0", guestSource: "u104", reviewedCatalogTransition: true };
  const parsed = api.parseArguments([...argv(), "--guest-source", "u104", "--reviewed-catalog-transition"]);
  assert.equal(parsed.reviewedCatalogTransition, true);
  const prepared = await api.preflightPreparation(current, fixture.ports);
  assert.deepEqual(prepared.host, migrationDescriptor);
  assert.deepEqual(prepared.report.catalog_transition, lifecycle.MAINLINE_CATALOG_TRANSITION);
  assert.equal(closedCatalogStartup.report.state, "exited_normally");
  assert.equal(closedCatalogStartup.report.failure.stage, "restoring");
  assert.equal(fixture.calls.filter(([kind]) => kind === "closed-catalog-source").length, 1);
  assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  await assert.rejects(api.preflightPreparation({ ...current, guestSource: "fresh" }, mockPorts().ports), /exact_existing_pair_only/);
  await assert.rejects(api.preflightPreparation({ ...current, outputRoot: options().outputRoot }, mockPorts().ports), /single_preparation_root/);
});

test("current a03 preparation is exact, create-only, two installed programs, historical provenance only", async () => {
  const fixture = mockPorts(), settings = currentOptions(), p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE;
  const parsed = api.parseArguments([...argv(), "--reviewed-profile", p.kind]);
  assert.equal(parsed.reviewedProfile, p.kind);
  assert.throws(() => api.parseArguments([...argv(), "--reviewed-profile", "arbitrary-current"]), /exact_current_candidate_profile/);
  const prepared = await api.preflightPreparation(settings, fixture.ports);
  assert.deepEqual(prepared.host, currentDescriptor);
  assert.equal(prepared.guest.program_root, p.guest_program_root);
  assert.deepEqual(prepared.guest.identity, p.guest_identity);
  assert.deepEqual(prepared.report.current_startup, { status: "not_observed" });
  assert.equal(prepared.report.historical_catalog_source.scope, "historical_provenance_only");
  assert.equal(prepared.report.historical_catalog_source.build_id, migrationDescriptor.build_id);
  assert.equal(prepared.report.historical_catalog_source.later_failed_startup.state, "unknown_owned_host_preserved");
  assert.equal(prepared.report.historical_catalog_source.later_failed_startup.normal_exit_proven, false);
  assert.equal(prepared.report.runtime_ready, false);
  assert.equal(prepared.report.execution_authorized, false);
  assert.equal(prepared.host.catalog_transition, undefined);
  assert.equal(fixture.calls.filter(([kind]) => kind === "install-receipt").length, 2);
  assert.equal(fixture.calls.filter(([kind]) => kind === "program").length, 2);
  assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  await api.prepareDescriptors(settings, fixture.ports);
  const writes = fixture.calls.filter(([kind]) => kind === "write");
  assert.equal(writes.length, 3);
  assert.ok(writes.every((row) => row[3].flag === "wx"));
  const occupied = mockPorts(); occupied.ports.lstat = async () => ({});
  await assert.rejects(api.prepareDescriptors(settings, occupied.ports), /fresh_output_required_no_adoption/);
  assert.equal(occupied.calls.some(([kind]) => ["source", "mkdir", "write"].includes(kind)), false);
});

test("current a03 profile refuses other roots, seals, versions, identities and install outcomes", async () => {
  for (const change of [
    (o) => { o.hostCandidate = migrationDescriptor.candidate; },
    (o) => { o.guestCandidate = api.U104_GUEST_SOURCE.program; },
    (o) => { o.outputRoot = options().outputRoot; }, (o) => { o.buildId = "0".repeat(64); },
    (o) => { o.manifestSha256 = "0".repeat(64); }, (o) => { o.expectedVersion = "0.1.0"; },
    (o) => { o.guestSource = "fresh"; }, (o) => { o.reviewedProfile = "arbitrary"; },
    (o) => { o.reviewedCatalogTransition = true; },
  ]) {
    const settings = currentOptions(), fixture = mockPorts(); change(settings);
    await assert.rejects(api.prepareDescriptors(settings, fixture.ports), /exact_current_candidate_preparation/);
    assert.deepEqual(fixture.calls, []);
  }
  for (const change of [
    (r) => { r.status = "failed"; }, (r) => { r.target_root = migrationDescriptor.candidate; },
    (r) => { r.build_id = migrationDescriptor.build_id; }, (r) => { r.manifest_sha256 = "0".repeat(64); },
    (r) => { r.version = "0.1.0"; }, (r) => { r.program_file_count = 0; },
    (r) => { r.data_created = true; }, (r) => { r.application_started = true; }, (r) => { r.overwrote_existing = true; },
  ]) {
    const fixture = mockPorts(), read = fixture.ports.readInstallReceipt;
    fixture.ports.readInstallReceipt = async (path) => { const value = await read(path); change(value); return value; };
    await assert.rejects(api.prepareDescriptors(currentOptions(), fixture.ports), /exact_current_install_receipt/);
    assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  }
  const wrongGuest = mockPorts();
  wrongGuest.ports.inspectGuestSource = async () => ({ ...u104Source, identity: { ...u104Source.identity, person_id: "0".repeat(64) } });
  await assert.rejects(api.preflightPreparation(currentOptions(), wrongGuest.ports), /exact_current_guest_identity/);
});

test("A02 preparation uses exact real-fresh receipt contracts and retains Reader retirement without claiming startup", async () => {
  const p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A02, old = api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01;
  const settings = currentOptions(p), fixture = mockPorts(p);
  const prepared = await api.preflightPreparation(settings, fixture.ports);
  assert.deepEqual(prepared.host.current_candidate_profile, p);
  assert.equal(prepared.guest.program_root, p.guest_program_root);
  assert.equal(prepared.guest.data_root, api.U104_GUEST_SOURCE.data);
  assert.deepEqual(prepared.report.current_startup, { status: "not_observed" });
  assert.equal(prepared.report.execution_authorized, false);
  assert.deepEqual(fixture.calls.filter(([kind]) => kind === "install-receipt").map(([, path]) => path),
    [p.host_install_receipt_path, p.guest_install_receipt_path]);
  assert.ok(fixture.calls.filter(([kind]) => kind === "program").every(([, , expected]) => expected.expectedModelAssets === "embedded"));
  const snapshot = structuredClone(closedCatalogStartup.report.observations.at(-1).data);
  snapshot.content = snapshot.content.filter((row) => row.content_id !== "yichen.reader");
  const proof = lifecycle.validateServerCatalogRestoration(prepared.host, snapshot, historical.baseline.server, stableMembers);
  assert.equal(proof.before_content.length, 11); assert.equal(proof.after_content.length, 5);
  for (const field of ["hostCandidate", "guestCandidate", "outputRoot", "buildId", "manifestSha256", "reviewedProfile"]) {
    const wrong = { ...settings, [field]: currentOptions(old)[field] }, f = mockPorts(p);
    await assert.rejects(api.preflightPreparation(wrong, f.ports), /exact_current_candidate_preparation/);
    assert.equal(f.calls.length, 0);
  }
  for (const change of [
    (r) => { r.status = "failed"; }, (r) => { r.target_root = old.host_program_root; },
    (r) => { r.build_id = old.build_id; }, (r) => { r.manifest_sha256 = old.manifest_sha256; },
    (r) => { r.data_created = true; }, (r) => { r.application_started = true; }, (r) => { r.overwrote_existing = true; },
  ]) {
    const f = mockPorts(p), read = f.ports.readInstallReceipt;
    f.ports.readInstallReceipt = async (path) => { const r = await read(path); change(r); return r; };
    await assert.rejects(api.preflightPreparation(settings, f.ports), /exact_current_install_receipt/);
    assert.equal(f.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  }
});

test("the 20261031 preparation selects only its two exact installed programs and new receipts, never historical readiness", async () => {
  const p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01, settings = currentOptions(p), fixture = mockPorts(p);
  assert.notEqual(p.build_id, api.MAINLINE_CURRENT_CANDIDATE_PROFILE.build_id);
  assert.notEqual(p.manifest_sha256, api.MAINLINE_CURRENT_CANDIDATE_PROFILE.manifest_sha256);
  const parsed = api.parseArguments(["--prepare", "--workspace", WORKSPACE, "--host-candidate", settings.hostCandidate,
    "--guest-candidate", settings.guestCandidate, "--output-root", settings.outputRoot,
    "--expected-build-id", settings.buildId, "--expected-manifest-sha256", settings.manifestSha256,
    "--expected-version", settings.expectedVersion, "--guest-source", "u104", "--reviewed-profile", p.kind]);
  assert.deepEqual(parsed, settings);
  const prepared = await api.preflightPreparation(settings, fixture.ports);
  assert.deepEqual(prepared.host.current_candidate_profile, p);
  assert.equal(prepared.host.candidate, p.host_program_root);
  assert.equal(prepared.host.previous_exit_path, currentDescriptor.previous_exit_path);
  assert.deepEqual(prepared.host.identity, currentDescriptor.identity);
  assert.equal(prepared.guest.program_root, p.guest_program_root);
  assert.equal(prepared.guest.data_root, api.U104_GUEST_SOURCE.data);
  assert.equal(prepared.guest.profile_root, api.U104_GUEST_SOURCE.profile);
  assert.deepEqual(prepared.guest.identity, p.guest_identity);
  assert.deepEqual(prepared.report.current_startup, { status: "not_observed" });
  assert.equal(prepared.report.historical_catalog_source.build_id, migrationDescriptor.build_id);
  assert.equal(prepared.report.historical_catalog_source.scope, "historical_provenance_only");
  assert.equal(prepared.report.historical_catalog_source.later_failed_startup.normal_exit_proven, false);
  assert.equal(prepared.report.runtime_ready, false);
  assert.equal(prepared.report.execution_authorized, false);
  assert.deepEqual(fixture.calls.filter(([kind]) => kind === "install-receipt").map(([, path]) => path),
    [p.host_install_receipt_path, p.guest_install_receipt_path]);
  assert.equal(fixture.calls.filter(([kind]) => kind === "program").length, 2);
  assert.ok(fixture.calls.filter(([kind]) => kind === "program").every(([, , expectation]) => expectation.expectedModelAssets === "embedded"));
  assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  await api.prepareDescriptors(settings, fixture.ports);
  const writes = fixture.calls.filter(([kind]) => kind === "write");
  assert.equal(writes.length, 3);
  assert.ok(writes.every((row) => row[3].flag === "wx"));
  assert.equal(writes.some((row) => row[1].endsWith(".attempt.json")), false);
});

test("preparation supplies embedded assets only after the exact new profile gates; legacy and a03 keep the default", async () => {
  for (const p of [null, api.MAINLINE_CURRENT_CANDIDATE_PROFILE, api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01]) {
    const fixture = mockPorts(p ?? undefined), settings = p ? currentOptions(p) : options();
    await api.preflightPreparation(settings, fixture.ports);
    const programs = fixture.calls.filter(([kind]) => kind === "program");
    assert.equal(programs.length, 2);
    for (const [, root, expectation] of programs) {
      assert.ok([settings.hostCandidate, settings.guestCandidate].includes(root));
      assert.equal(expectation.buildId, settings.buildId);
      assert.equal(expectation.manifestSha256, settings.manifestSha256);
      if (p === api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01) assert.equal(expectation.expectedModelAssets, "embedded");
      else assert.equal(Object.hasOwn(expectation, "expectedModelAssets"), false);
    }
  }
  const fixture = mockPorts(api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01);
  const settings = currentOptions(api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01);
  settings.buildId = api.MAINLINE_CURRENT_CANDIDATE_PROFILE.build_id;
  await assert.rejects(api.preflightPreparation(settings, fixture.ports), /exact_current_candidate_preparation/);
  assert.deepEqual(fixture.calls, []);
});

test("the new profile rejects old pins, old paths, cross-profile choices and invalid receipts before any output", async () => {
  const p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE_20261031_A01, old = api.MAINLINE_CURRENT_CANDIDATE_PROFILE;
  for (const change of [
    (o) => { o.hostCandidate = old.host_program_root; }, (o) => { o.guestCandidate = old.guest_program_root; },
    (o) => { o.outputRoot = resolve(old.descriptor_path, ".."); }, (o) => { o.buildId = old.build_id; },
    (o) => { o.manifestSha256 = old.manifest_sha256; }, (o) => { o.expectedVersion = "0.0.999"; },
    (o) => { o.reviewedProfile = old.kind; }, (o) => { o.reviewedProfile = `${p.kind}_other`; },
    (o) => { o.reviewedCatalogTransition = true; }, (o) => { o.guestSource = "fresh"; },
  ]) {
    const settings = currentOptions(p), fixture = mockPorts(p); change(settings);
    await assert.rejects(api.prepareDescriptors(settings, fixture.ports), /exact_current_candidate_preparation/);
    assert.deepEqual(fixture.calls, []);
  }
  for (const change of [
    (r) => { r.target_root = old.host_program_root; }, (r) => { r.build_id = old.build_id; },
    (r) => { r.manifest_sha256 = old.manifest_sha256; }, (r) => { r.status = "failed"; },
    (r) => { r.version = "0.0.999"; }, (r) => { r.program_file_count = 0; },
    (r) => { r.data_created = true; }, (r) => { r.application_started = true; }, (r) => { r.overwrote_existing = true; },
  ]) {
    const fixture = mockPorts(p), read = fixture.ports.readInstallReceipt;
    fixture.ports.readInstallReceipt = async (path) => { const value = await read(path); change(value); return value; };
    await assert.rejects(api.prepareDescriptors(currentOptions(p), fixture.ports), /exact_current_install_receipt/);
    assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  }
});

test("current source keeps the old closed validator on its old build and later failure unknown despite physical exit0", () => {
  const proof = lifecycle.validateHistoricalCatalogSource(currentDescriptor, currentCandidateHistory, historical.baseline.server, stableMembers);
  assert.equal(proof.scope, "historical_provenance_only");
  assert.equal(proof.later_failed_startup.complete_physical_exit_only, true);
  assert.equal(proof.later_failed_startup.normal_exit_proven, false);
  assert.throws(() => lifecycle.validateClosedCatalogStartup(currentDescriptor, closedCatalogStartup,
    historical.baseline.server, stableMembers), /explicit_reviewed_catalog_transition/);
  for (const change of [
    (s) => { s.descriptor.build_id = currentDescriptor.build_id; },
    (s) => { s.closedCatalogStartup.report.build_id = currentDescriptor.build_id; },
    (s) => { s.closedCatalogStartup.report.candidate = currentDescriptor.candidate; },
    (s) => { s.laterFailedStartup.report.state = "exited_normally"; },
    (s) => { s.laterFailedStartup.report.normal_close = { outcome: "exited_normally" }; },
    (s) => { s.laterFailedStartup.report.failure = null; },
    (s) => { s.laterFailedStartup.terminal.normal_exit_proven = true; },
    (s) => { s.laterFailedStartup.report.commands[5].outcome = "unknown"; },
    (s) => { s.laterFailedStartup.report.commands[5].command = "workspace.remote_capability.invoke"; },
    (s) => { s.laterFailedStartup.report.child_completion.stdout.writer_finish = false; },
    (s) => { s.laterFailedStartup.instance.candidate = currentDescriptor.candidate; },
    (s) => { s.laterFailedStartup.handoffExists = true; },
  ]) {
    const evidence = structuredClone(currentCandidateHistory); change(evidence);
    assert.throws(() => lifecycle.validateHistoricalCatalogSource(currentDescriptor, evidence, historical.baseline.server, stableMembers));
  }
  assert.throws(() => lifecycle.validateSource(currentDescriptor, { ...historical.source, currentCandidateHistory,
    currentStartup: { status: "current_normal_authentication_and_restoration_observed" } }), /cannot_claim_current_startup/);
  assert.throws(() => lifecycle.requireNewProcessAfterSource({ creation_ticks_utc:
    currentCandidateHistory.laterFailedStartup.report.original_process.creation_ticks_utc },
  { ...historical.source, currentCandidateHistory }), /not_after_closed_predecessor/);
});

test("unsafe or overlapping roots fail before source inspection or output creation", async () => {
  const changes = [
    (o) => { o.outputRoot = ".validation/not-absolute"; },
    (o) => { o.outputRoot = resolve(WORKSPACE, "data"); },
    (o) => { o.hostCandidate = resolve(WORKSPACE, ".validation/not-a-legacy-host-candidate"); },
    (o) => { o.guestCandidate = o.hostCandidate; },
    (o) => { o.outputRoot = resolve(api.REVIEWED_SOURCE.data, "child"); },
    (o) => { o.guestCandidate = resolve(o.outputRoot, "program"); },
    (o) => { o.buildId = "bad-seal"; },
  ];
  for (const change of changes) {
    const value = options(); change(value); const fixture = mockPorts();
    await assert.rejects(api.prepareDescriptors(value, fixture.ports));
    assert.equal(fixture.calls.length, 0);
  }
});

test("redirected parents, an existing root and unknown path observation are never adopted", async () => {
  for (const fault of ["redirected", "exists", "unknown"]) {
    const fixture = mockPorts();
    if (fault === "redirected") fixture.ports.ordinaryPath = async () => { throw new Error("redirected_source_refused"); };
    else if (fault === "exists") fixture.ports.lstat = async () => ({});
    else fixture.ports.lstat = async () => { throw Object.assign(new Error(), { code: "EACCES" }); };
    await assert.rejects(api.prepareDescriptors(options(), fixture.ports));
    assert.equal(fixture.calls.some(([kind]) => ["source", "program", "mkdir", "write"].includes(kind)), false);
  }
});

test("source or package failure never creates a fixture or changes original source files", async () => {
  for (const fault of ["source", "program", "proof"]) {
    const fixture = mockPorts();
    if (fault === "source") fixture.ports.inspectSource = async () => { throw new Error("host_lifecycle.original_synthetic_source_required"); };
    else if (fault === "program") fixture.ports.inspectCandidate = async () => { throw new Error("r16.launch_payload_binding_changed"); };
    else fixture.ports.inspectCandidate = async ({ candidate }) => ({ program_root: candidate,
      build_id: "c".repeat(64), manifest_sha256: options().manifestSha256 });
    await assert.rejects(api.prepareDescriptors(options(), fixture.ports));
    assert.equal(fixture.calls.some(([kind]) => ["mkdir", "write"].includes(kind)), false);
  }
});

test("only new reference descriptors are written exclusively; Data/profile, identity and attempt claims remain absent", async () => {
  const fixture = mockPorts();
  const report = await api.prepareDescriptors(options(), fixture.ports);
  assert.equal(report.status, "prepared_only_not_executed");
  assert.deepEqual(fixture.calls.filter(([kind]) => kind === "mkdir"), [["mkdir", options().outputRoot]]);
  const writes = fixture.calls.filter(([kind]) => kind === "write");
  assert.equal(writes.length, 3);
  for (const [, path, value, flags] of writes) {
    assert.equal(path.startsWith(`${options().outputRoot}\\`), true);
    assert.deepEqual(flags, { flag: "wx" });
    assert.equal(Object.hasOwn(value, "passphrase"), false);
    assert.equal(Object.hasOwn(value, "password"), false);
    assert.equal(path.endsWith(".attempt.json"), false);
  }
  assert.deepEqual([report.app_starts, report.authentication_attempts, report.server_initializations,
    report.secret_reads, report.model_requests], [0, 0, 0, 0, 0]);
});

test("a create or descriptor write failure is not retried, cleaned up, or converted into runtime readiness", async () => {
  for (const fault of ["mkdir", "write"]) {
    const fixture = mockPorts(); let attempts = 0;
    fixture.ports[fault === "mkdir" ? "mkdir" : "writeFile"] = async () => {
      attempts++; throw Object.assign(new Error(), { code: "EEXIST" });
    };
    await assert.rejects(api.prepareDescriptors(options(), fixture.ports));
    assert.equal(attempts, 1);
  }
});

const originalFetch = globalThis.fetch;
async function caseFixture(t, guestSource = "fresh") {
  const prefix = resolve(WORKSPACE, ".validation/mainline-existing-host-adapter-unit-");
  const root = await fsPromises.mkdtemp(prefix);
  t.after(async () => {
    globalThis.fetch = originalFetch;
    assert.equal(resolve(root).startsWith(prefix), true);
    await fsPromises.rm(root, { recursive: true, force: true });
  });
  await fsPromises.mkdir(resolve(root, "guest-data"));
  const settings = options(); settings.outputRoot = root;
  if (guestSource === "u104") { settings.guestSource = "u104"; settings.expectedVersion = "0.0.0"; }
  const prepared = await api.preflightPreparation(settings, mockPorts().ports);
  const baseline = historical.baseline, started = Date.now() - 1000;
  const processFor = (pid, program, time = started) => ({ pid, executable: resolve(program, "yichen.exe"),
    creation_ticks_utc: String(BigInt(time) * 10000n + 621355968000000000n) });
  const hostProcess = processFor(900001, settings.hostCandidate), guestProcess = processFor(900002, settings.guestCandidate);
  const runRoot = resolve(WORKSPACE, `.validation/pdi-20261017/android-host-sessions/run-${started}-f00d0001`);
  const hostIdentity = { ...prepared.host.identity, phase: "authenticated", setup_state: "ready", identity_count: 1, session_kind: "formal_device" };
  const guestIdentity = { ...(guestSource === "u104" ? u104Source.identity : { person_id: "8".repeat(64), personal_workspace_id: "a".repeat(32) }), device_id: "9".repeat(32),
    phase: "authenticated", setup_state: "ready", identity_count: 1, session_kind: "formal_device" };
  const report = structuredClone(historical.source.previousExit), handoff = structuredClone(historical.source.previousHandoff);
  for (const value of [report, handoff]) Object.assign(value, { root: runRoot, candidate: settings.hostCandidate,
    installation_root: settings.hostCandidate, build_id: settings.buildId, manifest_sha256: settings.manifestSha256,
    identity: hostIdentity, original_process: hostProcess, ready_at: new Date(started + 100).toISOString() });
  Object.assign(report, { descriptor_path: prepared.report.host_descriptor_path, state: "ready", started_at: new Date(started).toISOString(),
    process: { ...hostProcess, started_at_utc: new Date(started).toISOString() }, cold_observed_at: new Date(started - 1).toISOString(),
    native_personal_context: baseline.context, control_deadline: new Date(started + 100 + prepared.host.control_minutes * 60000).toISOString(),
    restored: { server: baseline.server, personal: baseline.personal, trust: baseline.trust } });
  for (const key of ["failure", "normal_close", "natural_exit", "controller_terminal", "child_completion", "exit_acknowledgement", "adoption_reconciliation"])
    delete report[key];
  report.cold_preflight.installation_root = settings.hostCandidate;
  report.stages = report.stages.filter((row) => row.stage !== "normal_exit");
  Object.assign(handoff, { test_control_root: resolve(runRoot, "test-control"), test_control_deadline: report.control_deadline,
    synthetic_credentials_path: prepared.host.credentials_path, native_personal_context: baseline.context,
    native_personal_hosting: baseline.personal.personal_hosting, server_snapshot: baseline.server, read_only_adoption: false });
  const control = structuredClone(baseline.server), owner = control.members.find((row) => row.role === "owner");
  const hostMember = owner.business_account_id ?? owner.member_id, guestMember = "7".repeat(32);
  const memberRole = control.roles.find((row) => row.kind === "member");
  control.members.push({ member_id: guestMember, business_account_id: guestMember, role: "member", primary_role_id: memberRole.role_id, status: "active" });
  const peers = Object.fromEntries(["host", "guest"].map((label) => [label, { label, record: { commands: [] } }]));
  const state = { control, calls: [], persisted: [], routesEnabled: false, wrongData: false, wrongAuth: false,
    badRoute: false, groups: new Map(), messages: new Map(), files: new Map(), previews: new Map(), sequence: 100,
    wireAt: Date.now(), wireId: "1".repeat(32) };
  const next = () => (++state.sequence).toString(16).padStart(32, "0");
  const directory = (label) => ({ members: control.members.map((row) => ({ member_id: row.business_account_id ?? row.member_id,
    role_id: row.primary_role_id, is_self: (row.business_account_id ?? row.member_id) === (label === "host" ? hostMember : guestMember) })) });
  const identities = { host: hostIdentity, guest: guestIdentity };
  const source = { owner_person_id: hostIdentity.person_id, personal_workspace_id: hostIdentity.personal_workspace_id };
  const world = JSON.stringify({ maps: [], ownerId: hostIdentity.person_id });
  const exportFor = (label) => JSON.stringify({ schema_version: 1, enabled: true, storage_error: null, dropped_records: 0,
    records_limit: 512, records: [{ timestamp_unix_ms: state.wireAt, stage: "session.request", action: "conversation.directory",
      effect: "read_only", code: null, dispatch_started: true, direction: label === "host" ? "server_host" : "client",
      endpoint: label === "host" ? "127.0.0.1:40001" : state.badRoute ? "127.0.0.1:4990" : "127.0.0.2:4990",
      message_id: state.wireId, trace_id: "2".repeat(32), source_digest: "3".repeat(64), session_digest: "4".repeat(64),
      connection_id: label === "host" ? "unit-current-wire-connection" : undefined }] });
  for (const label of ["host", "guest"]) peers[label].page = { url: () => "http://tauri.localhost/",
    evaluate: async (_operation, argument) => argument ? [...state.previews.get(new URL(argument).pathname.slice(1))] : exportFor(label) };
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ channels: [{ enabled: state.routesEnabled }] }) });
  const refuse = (code) => { throw Object.assign(new Error(`native: ${code}`), { semantic: true, commandBindingValid: true }); };
  const context = { workspace: WORKSPACE, fixtureRoot: root, workspaceId: baseline.server.workspace_id, preparation: prepared,
    hostLifecycle: { root: runRoot, report, handoff, evidence: { descriptorPath: prepared.report.host_descriptor_path,
      descriptor: prepared.host, instanceDescriptor: prepared.host, launchClaim: { root: runRoot }, source: historical.source } },
    processObservations: { observed_at_unix_ms: Date.now(), host: hostProcess, guest: guestProcess },
    host: { localHost: true, peer: peers.host, identity: hostIdentity, dataRoot: api.REVIEWED_SOURCE.data, memberId: hostMember },
    guest: { localHost: false, peer: peers.guest, identity: guestIdentity, dataRoot: prepared.guest.data_root, memberId: guestMember },
    caseFacts: [], persistFacts: async (stage) => { state.persisted.push({ stage, rows: structuredClone(context.caseFacts) }); },
    invoke: async (peer, _name, command, payload) => {
      const row = { command, outcome: "unknown" }; peer.record.commands.push(row); state.calls.push({ label: peer.label, command, payload });
      try {
        let result;
        if (command === "identity.auth_status") result = state.wrongAuth && peer.label === "guest"
          ? { ...guestIdentity, device_id: "0".repeat(32) } : identities[peer.label];
        else if (command === "desktop.version_maintenance") {
          const program = peer.label === "host" ? settings.hostCandidate : settings.guestCandidate;
          result = { pending: null, release: { build_id: settings.buildId }, program_root: program, installation_root: program,
            data_root: state.wrongData && peer.label === "guest" ? resolve(root, "startup-a01/data")
              : peer.label === "host" ? api.REVIEWED_SOURCE.data : prepared.guest.data_root };
        } else if (command === "beichen.frontend_embed_info") result = { url: "http://127.0.0.1:12345/#access_token=unit-no-provider" };
        else if (command === "runtime.mode_status") result = { mode: "personal", capability_policy: { workspace_client: true, circle_service: false } };
        else if (command === "server.control.snapshot") result = control;
        else if (command === "beichen.conversation_media_preview_open") {
          const id = next(); state.previews.set(id, Buffer.from(payload.media_ref.unit_bytes)); result = { preview_id: id, url: `http://yichen-attachment.localhost/${id}` };
        } else if (command === "beichen.conversation_attachment_preview_release") result = {};
        else {
          const action = payload.action, args = payload.arguments; let data;
          if (state.unknownAction === action) throw new Error("unit lost original native response");
          if (action === "conversation.directory") {
            if (peer.label === "guest") { state.wireAt = Date.now(); state.wireId = next(); }
            data = { directory: directory(peer.label) };
          } else if (action === "conversation.group_create") {
            const group = { thread_id: next(), creator_member_id: guestMember, member_count: 2 }; state.groups.set(group.thread_id, group); data = { result: group };
          } else if (action === "conversation.thread_members") data = { member_page: { kind: "group", members: [
            { member_id: hostMember }, { member_id: guestMember }] } };
          else if (action === "conversation.group_manage_list") {
            if (peer.label === "guest") refuse("remote.capability_operation_unsupported");
            data = { group_page: { groups: [...state.groups.values()] } };
          } else if (["conversation.group_dissolve", "conversation.group_manage_dissolve"].includes(action)) {
            if (!state.groups.has(args.thread_id) || peer.label === "host" && action === "conversation.group_dissolve") refuse("remote.capability_forbidden");
            state.groups.delete(args.thread_id); data = { result: { thread_id: args.thread_id } };
          } else if (["conversation.message_send", "conversation.content_message_send_v1", "conversation.file_message_send_v1"].includes(action)) {
            const thread = args.target.kind === "group" ? args.target.thread_id : args.target.kind === "public_room" ? "5".repeat(32) : "6".repeat(32);
            const message = { message_id: next(), thread_id: thread, author_member_id: peer.label === "host" ? hostMember : guestMember,
              body_text: args.body_text ?? args.text };
            const record = { message, content: args.content ?? { parts: [] } };
            const list = state.messages.get(thread) ?? []; list.push(record); state.messages.set(thread, list);
            if (args.files) state.files.set(message.message_id, args.files);
            data = { result: { thread: { thread_id: thread }, message: action === "conversation.content_message_send_v1" ? record : message } };
          } else if (action === "conversation.messages_list") data = { message_page: { messages: (state.messages.get(args.thread_id) ?? []).map((r) => r.message) } };
          else if (action === "conversation.content_messages_list_v1") data = { content_message_page: { messages: state.messages.get(args.thread_id) ?? [] } };
          else if (action === "conversation.file_metadata_v1") data = { metadata: { messages: [{ files: state.files.get(args.message_ids[0]) }] } };
          else if (action === "conversation.guest_media_capabilities_v1") data = { capabilities: { version: 1, capability: "conversation.guest-media.v1" } };
          else if (action === "pixel_room.world_read") data = { range: { source_channel: "published", revision: 1, source_revision: 1,
            total_byte_length: Buffer.byteLength(world), fragment: world, next_byte_offset: null, published_source: source } };
          else throw new Error(`Unexpected unit operation: ${action}`);
          result = { content_id: payload.content_id, action, data };
        }
        row.outcome = "succeeded"; return result;
      } catch (error) { row.outcome = error.semantic ? "failed" : "unknown"; throw error; }
    } };
  const bytes = Buffer.from("unit-media"), sha256 = createHash("sha256").update(bytes).digest("hex");
  const content = { parts: [false, true, false].map((animated, i) => ({ kind: "attachment", attachment: {
    media_ref: { animated, byte_length: bytes.length, sha256, unit_bytes: [...bytes] }, metadata: { sticker: i === 2, meme: false } } })) };
  const file = { file_ref: { byte_length: bytes.length, sha256 } };
  context.fixtures = Object.fromEntries(["host-to-guest", "guest-to-host"].map((label) => [label,
    { content, contentLegacyBody: "unit media body", files: [file] }]));
  context.saveFile = async ({ messageId }) => {
    const path = resolve(root, `unit-saved-${messageId}.bin`); await fsPromises.writeFile(path, bytes, { flag: "wx" }); return { path };
  };
  if (guestSource === "u104") {
    context.guestLoginResult = { device_created: false, status: guestIdentity };
    context.guestPreflight = { observed_at_unix_ms: started - 1, cold: { schema_version: 1, provider: "win32_toolhelp_readonly_v1",
      installation_root: settings.guestCandidate, data_root: api.U104_GUEST_SOURCE.data, inventory_complete: true, scope_classification_complete: true,
      processes: [], unresolved_relevant_processes: [], writer_lock: { exists: true, exclusive_read_open: true, bytes_read: 0 },
      postmaster_pid_exists: false, owned_webview_roots: [api.U104_GUEST_SOURCE.profile] } };
  }
  return { context, state, root };
}

test("existing admission validates the original live-cycle contract and current native facts without any Guest endpoint", async (t) => {
  const { context } = await caseFixture(t);
  const result = await api.assertExistingHostCaseContext(context);
  assert.equal(context.guest.endpoint, undefined);
  assert.equal(result.source_mode, "existing_host_personal_guest");
  assert.equal(result.real_tcp_route.client_source, "127.0.0.1:40001");
  assert.equal(result.real_tcp_route.host_target, "127.0.0.2:4990");
  assert.equal(result.real_tcp_route.ipc_trace_correlation_claimed, false);
});

test("reviewed migration is carried from original restoration into the original live-cycle gate, never an admission flag", async (t) => {
  const snapshot = closedCatalogStartup.report.observations.at(-1).data;
  const restored = await lifecycle.observeRestoration(migrationDescriptor, historical.baseline,
    async (_name, command) => structuredClone(command === "server.control.snapshot" ? snapshot
      : command === "workspace.interconnect.snapshot" ? historical.baseline.personal : historical.baseline.trust), stableMembers);
  const { context } = await caseFixture(t, "u104"), cycle = context.hostLifecycle;
  for (const value of [cycle.report, cycle.handoff]) Object.assign(value, { candidate: migrationDescriptor.candidate,
    installation_root: migrationDescriptor.candidate, build_id: migrationDescriptor.build_id, manifest_sha256: migrationDescriptor.manifest_sha256 });
  cycle.report.original_process.executable = resolve(migrationDescriptor.candidate, "yichen.exe");
  cycle.handoff.original_process = cycle.report.original_process;
  cycle.report.process.executable = cycle.report.original_process.executable;
  cycle.report.cold_preflight.installation_root = migrationDescriptor.candidate;
  cycle.report.descriptor_path = lifecycle.MAINLINE_CATALOG_TRANSITION.descriptor_path;
  cycle.report.restored = restored;
  cycle.report.closed_catalog_startup = lifecycle.validateClosedCatalogStartup(migrationDescriptor,
    closedCatalogStartup, historical.baseline.server, stableMembers);
  cycle.handoff.server_snapshot = restored.server;
  cycle.evidence = { ...cycle.evidence, descriptorPath: cycle.report.descriptor_path,
    descriptor: migrationDescriptor, instanceDescriptor: migrationDescriptor,
    source: { ...historical.source, closedCatalogStartup } };
  assert.doesNotThrow(() => lifecycle.validateDescriptorCycle(cycle.root, cycle.handoff, cycle.report, cycle.evidence));
  delete cycle.report.restored.server_catalog_transition;
  assert.throws(() => lifecycle.validateDescriptorCycle(cycle.root, cycle.handoff, cycle.report, cycle.evidence), /current_original_server_restore/);
});

test("current a03 cycle needs its own native authentication, build, restored catalog/TLS and fresh four-root cold proof", async (t) => {
  const snapshot = closedCatalogStartup.report.observations.at(-1).data;
  const restored = await lifecycle.observeRestoration(currentDescriptor, historical.baseline,
    async (_name, command) => structuredClone(command === "server.control.snapshot" ? snapshot
      : command === "workspace.interconnect.snapshot" ? historical.baseline.personal : historical.baseline.trust), stableMembers);
  const { context } = await caseFixture(t, "u104"), cycle = context.hostLifecycle, p = api.MAINLINE_CURRENT_CANDIDATE_PROFILE;
  for (const value of [cycle.report, cycle.handoff]) Object.assign(value, { candidate: p.host_program_root,
    installation_root: p.host_program_root, build_id: p.build_id, manifest_sha256: p.manifest_sha256 });
  cycle.report.original_process.executable = resolve(p.host_program_root, "yichen.exe");
  cycle.handoff.original_process = cycle.report.original_process;
  cycle.report.process.executable = cycle.report.original_process.executable;
  cycle.report.descriptor_path = p.descriptor_path;
  const profiles = lifecycle.coldProfileRoots(currentDescriptor, historical.source.previousExit);
  Object.assign(cycle.report.cold_preflight, { installation_root: p.host_program_root,
    owned_webview_roots: [profiles.oldWebview, ...profiles.extraOwnedWebviews],
    reviewed_owned_webview_profile: p.kind, owned_webview_profile_scope: "preflight_original_preauth_plus_three_historical" });
  cycle.report.restored = restored;
  cycle.report.observations.find((row) => row.command === "desktop.version_maintenance").data = {
    pending: null, release: { build_id: p.build_id }, program_root: p.host_program_root, installation_root: p.host_program_root,
    data_root: resolve(p.source_session_root, "host-data") };
  cycle.report.historical_catalog_source = lifecycle.validateHistoricalCatalogSource(currentDescriptor,
    currentCandidateHistory, historical.baseline.server, stableMembers);
  cycle.report.current_startup = lifecycle.validateCurrentCandidateStartup(currentDescriptor, cycle.report, historical.baseline, stableMembers);
  cycle.handoff.current_startup = cycle.report.current_startup;
  cycle.handoff.server_snapshot = restored.server;
  cycle.evidence = { ...cycle.evidence, descriptorPath: p.descriptor_path, descriptor: currentDescriptor,
    instanceDescriptor: currentDescriptor, source: { ...historical.source, currentCandidateHistory, currentStartup: { status: "not_observed" } } };
  assert.doesNotThrow(() => lifecycle.validateDescriptorCycle(cycle.root, cycle.handoff, cycle.report, cycle.evidence));
  assert.equal(cycle.report.current_startup.build_id, p.build_id);
  assert.equal(cycle.report.historical_catalog_source.build_id, migrationDescriptor.build_id);
  for (const change of [
    (c) => { c.report.current_startup = { status: "not_observed" }; },
    (c) => { delete c.report.historical_catalog_source; },
    (c) => { c.report.authentication.outcome = "unknown"; },
    (c) => { c.report.observations.find((row) => row.command === "desktop.version_maintenance").data.release.build_id = migrationDescriptor.build_id; },
    (c) => { c.report.cold_preflight.owned_webview_roots.pop(); },
    (c) => { c.report.cold_preflight.postmaster_pid_exists = true; },
    (c) => { c.report.restored.server.listener.tls_fingerprint = "0".repeat(64); },
    (c) => { c.report.restored.server.roles.pop(); },
    (c) => { c.report.descriptor_path = migrationDescriptor.catalog_transition.descriptor_path; },
  ]) {
    const changed = structuredClone(cycle); change(changed);
    assert.throws(() => lifecycle.validateDescriptorCycle(changed.root, changed.handoff, changed.report, changed.evidence));
  }
});

test("fresh entry still rejects the existing Data even with two convincing unused endpoint strings", async (t) => {
  const { context, state } = await caseFixture(t);
  context.host.endpoint = "https://127.0.0.2:4990"; context.guest.endpoint = "https://127.0.0.3:4991";
  const { runServerCommunicationCases } = await import("./winwin-communication-cases.mjs");
  await assert.rejects(runServerCommunicationCases(context), /isolated fixture Data/);
  assert.equal(state.calls.length, 0);
});

test("existing entry reuses the entire original communication body with the fixed source gate and original mutation keys", async (t) => {
  const { context, state } = await caseFixture(t);
  const { runExistingHostCommunicationCases } = await import("./winwin-communication-cases.mjs");
  const result = await runExistingHostCommunicationCases(context);
  assert.equal(result.status, "passed"); assert.equal(result.lanes.length, 2);
  assert.equal(result.source_admission.source_mode, "existing_host_personal_guest");
  assert.equal(result.source_admission.caseContext, undefined);
  assert.equal(context.caseFacts.length, 6);
  for (const fact of context.caseFacts) {
    const before = state.persisted.find((row) => row.stage === "original_mutation_admitted_before_dispatch"
      && row.rows.some((value) => value.mutation_id === fact.mutation_id && value.dispatched === false));
    assert.ok(before); assert.equal(fact.outcome, "succeeded");
    const submitted = state.calls.find((row) => row.payload?.idempotency_key === fact.mutation_id);
    assert.equal(submitted.payload.arguments.mutation_id, fact.mutation_id);
  }
});

test("the no-picker native subset covers real group call ordering/authority and original pixel reads, not full WW01-WW10", async (t) => {
  const { context, state } = await caseFixture(t);
  const result = await api.runExistingHostNativeCases(context);
  assert.equal(result.status, "passed_native_subset_only");
  assert.equal(result.pixel_source.owner_person_id, context.host.identity.person_id);
  assert.equal(state.groups.size, 0);
  assert.equal(context.caseFacts.filter((row) => row.outcome === "failed").length, 2);
  assert.equal(state.calls.some((row) => row.command === "server.initialization_start" || row.command === "identity.create"), false);
  assert.ok(result.limitations.some((text) => text.includes("twenty-minute")));
});

test("fake native identity/Data/role/process/route, enabled model routes and an old lifecycle all stop before case mutations", async (t) => {
  const changes = [
    (f) => { f.state.wrongAuth = true; }, (f) => { f.state.wrongData = true; },
    (f) => { f.state.control.members.at(-1).role = "owner"; },
    (f) => { f.context.processObservations.host.pid++; }, (f) => { f.state.badRoute = true; },
    (f) => { f.state.routesEnabled = true; }, (f) => { f.context.hostLifecycle.report.process.exit = { code: 0, signal: null }; },
  ];
  for (const change of changes) {
    const fixture = await caseFixture(t); change(fixture);
    await assert.rejects(api.runExistingHostNativeCases(fixture.context));
    assert.equal(fixture.state.calls.some((row) => row.payload?.effect === "mutation"), false);
  }
});

test("a missing pre-dispatch journal prevents writes; Unknown preserves its exact key and stops without dissolution or replay", async (t) => {
  const failed = await caseFixture(t);
  failed.context.persistFacts = async () => { throw new Error("unit persistence unavailable"); };
  await assert.rejects(api.runExistingHostNativeCases(failed.context));
  assert.equal(failed.state.calls.some((row) => row.payload?.effect === "mutation"), false);
  assert.equal(failed.context.caseFacts[0].outcome, "no_effect_before_dispatch");
  const unknown = await caseFixture(t); unknown.state.unknownAction = "conversation.group_create";
  await assert.rejects(api.runExistingHostNativeCases(unknown.context), (error) => error.unknown === true);
  assert.equal(unknown.context.caseFacts.length, 1);
  assert.equal(unknown.context.caseFacts[0].outcome, "unknown");
  assert.equal(unknown.state.calls.filter((row) => row.payload?.action === "conversation.group_create").length, 1);
  assert.equal(unknown.state.calls.some((row) => row.payload?.action?.includes("dissolve")), false);
});

test("the explicit U104 lane uses the real large historical report and exact existing Data without inventing a historical device", async (t) => {
  assert.equal(u104Source.source_report_path, api.U104_GUEST_SOURCE.report);
  assert.equal(u104Source.historical_device_id, null);
  assert.equal(Object.hasOwn(u104Source.identity, "device_id"), false);
  const parsed = api.parseArguments([...argv(), "--guest-source", "u104", "--expected-version", "0.0.0"]);
  assert.equal(parsed.guestSource, "u104"); assert.equal(parsed.expectedVersion, "0.0.0");
  const fixture = await caseFixture(t, "u104"), guest = fixture.context.preparation.guest;
  assert.equal(guest.data_root, api.U104_GUEST_SOURCE.data);
  assert.equal(guest.expected_version, "0.0.0");
  assert.equal(guest.origin, "existing_u104_normal_identity");
  assert.equal(guest.kind, "mainline_existing_u104_personal_guest_preparation");
  assert.equal(guest.identity.device_id, undefined);
  const result = await api.assertExistingHostCaseContext(fixture.context);
  assert.equal(result.source_mode, "existing_host_personal_guest");
  assert.equal(fixture.state.calls.some((row) => row.command === "identity.create" || row.command === "server.initialization_start"), false);
});

test("U104 login may not create a device, borrow startup Data, or use historical cold in place of current cold", async (t) => {
  for (const change of [
    (c) => { c.guestLoginResult.device_created = true; },
    (c) => { c.guestLoginResult.status = { ...c.guestLoginResult.status, person_id: "0".repeat(64) }; },
    (c) => { c.guestPreflight.cold.data_root = resolve(c.fixtureRoot, "startup-a02/data"); },
    (c) => { c.guestPreflight.cold.processes.push({ pid: 42 }); },
    (c) => { c.guestPreflight.observed_at_unix_ms -= 31_000; },
  ]) {
    const fixture = await caseFixture(t, "u104"); change(fixture.context);
    await assert.rejects(api.assertExistingHostCaseContext(fixture.context));
    assert.equal(fixture.state.calls.some((row) => row.payload?.effect === "mutation"), false);
  }
});

test("the U104 report contract rejects incomplete exit/output/cold and never widens its exact source paths", async () => {
  const report = { schema_version: 1, status: "completed_with_ui_evidence_and_gaps",
    exit_observation: "normal_exit_owned_completion_scoped_cold_proven",
    restrictions: { identity_creation: false, server_initialization: false, login_replay: false, forced_termination: false, model_requests: 0 },
    peers: [{ label: "u104-local-joint", data_root: api.U104_GUEST_SOURCE.data, executable: resolve(api.U104_GUEST_SOURCE.program, "yichen.exe"),
      identity: { ...u104Source.identity, device_created: false, session_kind: "formal_device" }, natural_exit: { code: 0, signal: null },
      process: { pid: historical.source.previousExit.original_process.pid, exit: { code: 0, signal: null } },
      output_completion: structuredClone(historical.source.previousExit.child_completion) }],
    postflight_cold: { schema_version: 1, provider: "win32_toolhelp_readonly_v1", installation_root: api.U104_GUEST_SOURCE.program,
      data_root: api.U104_GUEST_SOURCE.data, inventory_complete: true, scope_classification_complete: true,
      processes: [], unresolved_relevant_processes: [], writer_lock: { exists: true, exclusive_read_open: true, bytes_read: 0 },
      postmaster_pid_exists: false, owned_webview_roots: [api.U104_GUEST_SOURCE.profile] } };
  const inspect = (value) => api.inspectU104GuestSource(WORKSPACE, { readReport: async (path, maximum) => {
    assert.equal(path, api.U104_GUEST_SOURCE.report); assert.equal(maximum, 16 * 1024 * 1024); return value;
  } });
  await inspect(report);
  for (const change of [
    (r) => { r.peers[0].data_root = resolve(WORKSPACE, "data"); },
    (r) => { r.peers[0].identity.device_created = true; },
    (r) => { r.peers[0].output_completion.stderr.writer_close = false; },
    (r) => { r.postflight_cold.writer_lock.exclusive_read_open = false; },
    (r) => { r.postflight_cold.owned_webview_roots = [resolve(WORKSPACE, ".validation/unrelated-profile")]; },
  ]) { const changed = structuredClone(report); change(changed); await assert.rejects(inspect(changed)); }
});
