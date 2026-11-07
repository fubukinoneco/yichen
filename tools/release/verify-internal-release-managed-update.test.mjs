import assert from "node:assert/strict";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import test from "node:test";
import { managedLoginSelection, parseArguments, startAndRegisterBaseline, validateCommit, validateManifest, validateManagedSourceHistory,
  validatePreview } from "./verify-internal-release-update.mjs";

const base = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
const source = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
const sourceSha = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
const baseSha = "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737";
const target = "b".repeat(64), sha = "c".repeat(64), sid = "d".repeat(64);
const sourceSid = "e".repeat(64);
const descriptorFor = (paths) => ({ schema_version: 1, installation_root: paths.installation, data_root: paths.data,
  base_build_id: base, active_build_id: source, previous_build_id: null, session_id: sourceSid });
const args = () => ["--execute-reviewed-update", "--fresh-receipt", ".validation/fresh/receipt.json", "--baseline-build-id", source,
  "--baseline-manifest-sha256", sourceSha, "--candidate-root", "build/target", "--installer", "build/target.exe",
  "--expected-build-id", target, "--expected-manifest-sha256", sha, "--expected-installer-sha256", sha, "--evidence-root", ".validation/update"];
const managedArgs = () => ["--managed-source", ...["original", "supplement", "settlement"].flatMap((name) =>
  [`--managed-${name}-receipt`, `.validation/${name}/receipt.json`, `--managed-${name}-sha256`, sha])];
const matrix = JSON.parse(await readFile(new URL("../../architecture/sidecar_schema_matrix.json", import.meta.url)));
const catalog = JSON.parse(await readFile(new URL("../../architecture/persistent_owner_catalog.json", import.meta.url)));
const output = () => ({ complete: true, timed_out: false, missing_facts: [], first_failure: null,
  child_exit: { code: 0, signal: null }, child_close: { code: 0, signal: null }, spawn_error: null, child_error: null,
  ...Object.fromEntries(["stdout", "stderr"].map((key) => [key, Object.fromEntries(
    ["readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"].map((name) => [name, true]))])) });

test("managed notebook arguments are explicit complete pins and cannot silently activate or load full owner hooks", () => {
  assert.ok(parseArguments([...args(), ...managedArgs()]).managedSource.original.sha256);
  assert.equal(parseArguments(args()).managedSource, undefined);
  for (const mutation of [managedArgs().slice(1), managedArgs().slice(0, -2), [...managedArgs(), "--owner-hooks", "tools/verify/internal-release-owner-readback.mjs"]])
    assert.throws(() => parseArguments([...args(), ...mutation]), /managed_source_arguments_invalid/);
});

function fixtures() {
  const installation = resolve("I:/yichen/.validation/synthetic-managed/installed-baseline");
  const paths = { installation, data: join(installation, "data"), backup: resolve("I:/yichen/.validation/synthetic-managed-update/backup") };
  const activation = descriptorFor(paths), program = join(installation, "releases", source);
  const expected = { managedSource: {}, baselineBuildId: source, baselineManifestSha256: sourceSha, buildId: target,
    installationBaseBuildId: base, sourceActivation: activation, sourceProgramRoot: program, ownerCatalogTransition: "same_contract" };
  const plan = { schema_version: 1, ready: true, scope: "whole_release_program_only", installation_layout: "managed_activation",
    activation, installation_root: installation, resource_root: program, data_root: paths.data, backup_root: paths.backup,
    current_build_id: source, candidate_build_id: target, candidate_root: resolve("I:/yichen/build/staged-candidate") };
  const locator = { session_id: sid, journal_path: join(paths.backup, `yichen-upgrade-${sid}`, "maintenance-journal.json") };
  const candidate = { ...activation, active_build_id: target, previous_build_id: source, session_id: sid };
  const completion = { schema_version: 1, outcome: "committed", phase: "activated_without_data_migration", current_build_id: source,
    candidate_build_id: target, active_build_id: target, session_id: sid, journal_path: locator.journal_path, error: null, error_code: null,
    application_started: true, authenticated_owner_readback_performed: false };
  const journal = { schema_version: 2, phase: completion.phase, error_code: null, inventory_sha256: sha, owner_validation: null,
    program_only_validation: { scope: "whole_release_program_only_no_data_migration", data_snapshot_unchanged: true,
      owner_contracts_unchanged: true, authenticated_owner_readback_performed: false }, request: { session_id: sid, expected_build_id: target,
      installation_root: installation, program_root: program, data_root: paths.data, backup_root: paths.backup, candidate_root: plan.candidate_root },
    activation: { previous: activation, candidate } };
  return { paths, expected, plan, locator, candidate, completion, journal };
}

test("managed notebook preview/commit bind active source root, fixed base, previous active and original descriptor without weakening flat rules", () => {
  const f = fixtures();
  validatePreview(f.plan, f.paths, f.expected);
  const check = (value = f) => validateCommit(value.completion, value.journal, value.candidate, value.plan, value.locator, value.paths, value.expected);
  check();
  for (const change of ["resource-base", "journal-base", "first-adoption", "base-replaced", "old-session", "wrong-previous"] ) {
    const x = structuredClone(f);
    if (change === "resource-base") x.plan.resource_root = x.paths.installation;
    if (change === "journal-base") x.journal.request.program_root = x.paths.installation;
    if (change === "first-adoption") x.journal.activation.previous.active_build_id = null;
    if (change === "base-replaced") x.candidate.base_build_id = source;
    if (change === "old-session") x.journal.activation.previous = { ...x.journal.activation.previous, session_id: sid };
    if (change === "wrong-previous") x.candidate.previous_build_id = base;
    assert.throws(() => { validatePreview(x.plan, x.paths, x.expected); check(x); }, /internal_update\./, change);
  }
  assert.throws(() => check({ ...f, expected: { ...f.expected, managedSource: undefined } }), /first_adoption_descriptor_mismatch/);
});

test("managed notebook target admits exactly pinned a07 plus active a08, while ordinary callers retain single-source rules", () => {
  const f = fixtures(), manifest = { schema_version: 2, product: "\u6613\u8fb0", version: "0.1.1", platform: "windows-x86_64",
    executable: "yichen.exe", data_directory: "data", build_id: target, package_profile: "internal", release_channel: "internal",
    release_role: "update", distribution: "portable-release", model_assets: "embedded", temporary_auth_bypass_capable: false,
    activation: { schema_version: 1, startup_protocol: 1, selection: "whole_release", maintenance_policy: "program_only_no_migration",
      validated_from_build_ids: [base, source] }, maintenance: { schema_version: 3, helper: "runtime/maintenance/yichen-updater.exe",
      owner_schema_matrix: {}, sidecar_schema_matrix: matrix, persistent_owner_catalog: catalog }, program_files: [
      { path: "yichen.exe", size_bytes: 1, sha256: sha }, { path: "runtime/maintenance/yichen-updater.exe", size_bytes: 1, sha256: sha }] };
  validateManifest(manifest, target, source, { managedSourceActivation: f.expected.sourceActivation });
  assert.throws(() => validateManifest(manifest, target, source), /only_a01_from_allowed/);
  for (const ids of [[source], [base], [source, base], [base, source, sha]])
    assert.throws(() => validateManifest({ ...manifest, activation: { ...manifest.activation, validated_from_build_ids: ids } }, target, source,
      { managedSourceActivation: f.expected.sourceActivation }), /managed_supported_sources_invalid/);
});

test("managed notebook historical source must be original exact HOLD commit plus independently settled NSIS and App, never a green status substitute", () => {
  const f = fixtures(), references = { original: { path: "original", sha256: sha }, supplement: { path: "supplement", sha256: sha } };
  const history = { kind: "historical_owner_subphases_validated", references, summary: { original_upgraded_instance_cpu_verified: false } };
  const original = { kind: "internal_release_same_schema_update", status: "HOLD_failed_or_unknown_no_replay", counters: { original_update_attempts: 1 },
    seals: { baseline_build: base, baseline_manifest_sha256: baseSha, candidate_build: source, candidate_manifest_sha256: sourceSha },
    commit: { outcome: "committed", session_id: sourceSid }, installation: f.paths.installation, data: f.paths.data };
  const settlement = { kind: "internal_release_original_instance_settlement", status: "passed", history: references,
    natural_exit: { status: "exited", natural_exit_code: 0, timed_out: false }, exit_acknowledgement: { kind: "acknowledged", accepted: true },
    original_installer_natural_exit: { code: 0, signal: null }, installer_output_completion: output() };
  const check = (o = original, s = settlement, d = f.expected.sourceActivation) => validateManagedSourceHistory(history, o, s, d, f.paths, f.expected);
  assert.equal(check().installationBaseBuildId, base);
  assert.throws(() => check({ ...original, status: "passed" }), /managed_source_not_exact_a08/);
  assert.throws(() => check(original, { ...settlement, original_installer_natural_exit: { code: 2, signal: null } }), /not_settled/);
  assert.throws(() => check(original, { ...settlement, installer_output_completion: { ...output(), complete: false } }), /output/);
  assert.throws(() => check(original, settlement, { ...f.expected.sourceActivation, active_build_id: target }), /descriptor_invalid/);
});

test("managed notebook login explicitly selects the new account/person package even if the old first identity remains default", () => {
  const f = fixtures(), person = "a".repeat(64), device = "b".repeat(32), account = "new-synthetic-account";
  const selected = { person_id: person, account_name: account, package_path: join(f.paths.data, "identities", person, "formal.yid") };
  const first = { person_id: "f".repeat(64), account_name: "old-account", package_path: "not-the-new-package" };
  const initial = { phase: "locked", identity_count: 2, default_identity: first, identities: [first, selected] };
  const result = managedLoginSelection(initial, { person_id: person, device_id: device }, account, f.paths);
  assert.equal(result.selected_person_id, person); assert.equal(result.expected_device_id, device);
  assert.equal(result.default_person_before_login, first.person_id);
  assert.equal(result.method, "explicit_in_memory_account_name_not_default_identity");
  for (const rows of [[first], [first, { ...selected, account_name: "different" }], [first, { ...selected, person_id: first.person_id }],
    [first, { ...selected, package_path: first.package_path }], [selected, selected]])
    assert.throws(() => managedLoginSelection({ ...initial, identities: rows }, { person_id: person, device_id: device }, account, f.paths), /internal_update\./);
});

test("managed notebook registration launches active a08, retains existing N identities, claims before its one new identity and never reseeds old sentinel", async (t) => {
  const workspace = await mkdtemp(join(tmpdir(), "managed-notebook-register-"));
  assert.match(workspace, /^I:\\/i);
  t.after(async () => { assert.ok(resolve(workspace).startsWith(resolve(tmpdir()) + sep)); await rm(workspace, { recursive: true, force: true }); });
  const fixtureRoot = join(workspace, ".validation/fresh"), installation = join(fixtureRoot, "installed-baseline"), data = join(installation, "data"), root = join(workspace, ".validation/update");
  const person = "a".repeat(64), device = "b".repeat(32), ws = "c".repeat(32), packagePath = join(data, "identities", person, "formal.yid");
  await mkdir(join(data, "identities", person), { recursive: true }); await mkdir(root, { recursive: true });
  await writeFile(packagePath, "synthetic identity export fixture");
  await writeFile(join(data, "internal-update-preservation.txt"), "Synthetic Internal next-update preservation probe.\n");
  await mkdir(join(data, "internal-update-empty"));
  const program = join(installation, "releases", source), calls = [], claimPath = join(workspace, ".validation", `managed-notebook-${sha}-${target}.claim.json`);
  const report = { kind: "internal_release_managed_notebook_update", managed_source: { source_active_descriptor: { sha256: sha }, frozen_active_descriptor: { path: "snapshot", sha256: sha } },
    counters: { identity_creates: 0, path_lstat_calls: 0, path_realpath_calls: 0 }, processes: [] };
  let authReads = 0;
  const identity = { phase: "authenticated", session_kind: "formal_device", person_id: person, device_id: device, personal_workspace_id: ws, identity_count: 3 };
  const context = { prepared: true, phase: "prepared", paths: { workspace, fixtureRoot, installation, data, root }, report,
    expected: { managedSource: {}, sourceProgramRoot: program, buildId: target, baselineBuildId: source }, account: "synthetic-new", passphrase: "private-memory-only",
    environment: () => ({}), persistProgress: async () => {}, check: async (_name, fn) => fn(), native: {
      availablePort: async () => 12345, startOwned(executable, _args, options) { assert.equal(executable, join(program, "yichen.exe")); assert.equal(options.cwd, program); return { row: { pid: 123, executable } }; },
      connectNative: async (_port, _report, owned) => ({ childRecord: owned }) },
    call: async (_name, command) => {
      calls.push(command);
      if (command === "identity.auth_status") return authReads++ ? identity : { phase: "locked", identity_count: 2 };
      if (command === "identity.create") { assert.ok((await readFile(claimPath, "utf8")).includes('"automatic_reclaim_permitted": false')); return { status: { ...identity, phase: "backup_confirmation_required" }, device_created: true, package_location: packagePath }; }
      if (command === "identity.confirm_backup") return { status: identity };
      if (command === "desktop.version_maintenance") return { release: { build_id: source }, program_root: program, installation_root: installation, data_root: data, pending: null };
      assert.fail(command);
    } };
  await startAndRegisterBaseline(context);
  assert.equal(report.managed_registration.initial_identity_count, 2); assert.equal(report.managed_registration.identity_count_after, 3);
  assert.equal(report.counters.identity_creates, 1); assert.equal(calls.filter((command) => command === "identity.create").length, 1);
  assert.equal(report.managed_registration.original_identity_relogin_claimed, false);
  assert.ok(!JSON.stringify(report).includes(context.passphrase));
  await assert.rejects(startAndRegisterBaseline(context), /phase_already_attempted_no_replay/);
});
