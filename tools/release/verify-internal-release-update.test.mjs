import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { lstat, mkdtemp, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { PassThrough } from "node:stream";
import test from "node:test";
import { isDeepStrictEqual } from "node:util";
import { runInNewContext } from "node:vm";
import { gunzipSync } from "node:zlib";
import { parseArguments, pathsFor, safeFailure, seedOwners, startAndRegisterBaseline, startUpdateAndCloseBaseline,
  validateManifest, validateProbeProgramPair, validPersistentOwnerCatalog, validateOwnerReadbackResult,
  classifyOwnerCatalogTransition, validateProgramOnlyValidation, readbackAndCloseProbe, execute,
  closeUnstartedUpdateBaselineAfterFailure, closeVerifierResourcesAfterFailure, INSTALLER_OBSERVATION_BUDGETS,
  observeInstallerCompletion, preflightInstallerEligibility, startObservedUpdateInstaller, waitForInstallerStage, observeCommit, prepareSession,
  withoutExternalBeichenRuntime, validateInstallerReceipt, closeReadbackProbe, readCommittedResult, captureFailureUiOnce,
  capturePublicCredentialRefsOnce, observeStandardTaskReadOnce, continueOriginalCommitObservation,
  releaseSlot, validateCommit } from "./verify-internal-release-update.mjs";
import { observeOwnedChild, waitForOwnedCompletion } from "../verify/native-session.mjs";

const baseline = "a".repeat(64);
const probe = "b".repeat(64);
const sha = "c".repeat(64);
const persistentOwners = JSON.parse(await readFile(new URL("../../architecture/sidecar_schema_matrix.json", import.meta.url), "utf8"));
const persistentCatalog = JSON.parse(await readFile(new URL("../../architecture/persistent_owner_catalog.json", import.meta.url), "utf8"));
const argumentsFor = () => ["--execute-reviewed-update", "--fresh-receipt", ".validation/fresh/receipt.json",
  "--baseline-build-id", baseline, "--baseline-manifest-sha256", sha, "--candidate-root", "build/probe",
  "--installer", "build/probe-setup.exe", "--expected-build-id", probe, "--expected-manifest-sha256", sha,
  "--expected-installer-sha256", sha, "--evidence-root", ".validation/update"];

function manifest(role = "baseline") {
  return { schema_version: 2, product: "易辰", version: "0.2.0", platform: "windows-x86_64", executable: "yichen.exe",
    data_directory: "data", build_id: role === "baseline" ? baseline : probe, package_profile: "internal",
    release_channel: "internal", release_role: role, distribution: "portable-release", model_assets: "not-staged",
    temporary_auth_bypass_capable: false, activation: { schema_version: 1, startup_protocol: 1, selection: "whole_release",
      maintenance_policy: "program_only_no_migration", validated_from_build_ids: role === "baseline" ? [] : [baseline] },
    maintenance: { schema_version: 3, helper: "runtime/maintenance/yichen-updater.exe", owner_schema_matrix: {},
      sidecar_schema_matrix: structuredClone(persistentOwners), persistent_owner_catalog: structuredClone(persistentCatalog) }, program_files: [
      { path: "yichen.exe", size_bytes: 1, sha256: sha },
      { path: "runtime/maintenance/yichen-updater.exe", size_bytes: 1, sha256: sha }] };
}

const a07Build = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
const a07ManifestSha = "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737";
const a08Build = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
const a08ManifestSha = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
const a09Build = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73";
const a09ManifestSha = "d2f50a55a90c6d0a50ebb157021db44e03786a5ae12a83a3f97584963b50dd0b";
const digest = (value) => createHash("sha256").update(value).digest("hex");
const deferredMemeScope = "a07_empty_meme_catalog_schema_0_to_1";
const withCatalog = (manifest, catalog) => ({ ...manifest, maintenance: { ...manifest.maintenance, persistent_owner_catalog: catalog } });
const readA07 = async () => JSON.parse(await readFile(new URL("../../apps/yichen-maintenance/tests/fixtures/a07/yichen-release-manifest.json", import.meta.url), "utf8"));
let archivedA08;
const readA08 = () => archivedA08 ??= readFile(new URL("../../apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz", import.meta.url))
  .then((bytes) => JSON.parse(gunzipSync(bytes).toString("utf8")));

test("exact a07 historical source requires its original manifest and catalog", async () => {
  const source = await readA07();
  assert.ok(validateManifest(source, a07Build, null, { verifiedManifestSha256: a07ManifestSha }).size > 2);
  assert.throws(() => validateManifest(source, a07Build, null), /maintenance_contract_invalid/);
  assert.throws(() => validateManifest(source, a07Build, null, { verifiedManifestSha256: sha }), /maintenance_contract_invalid/);
  assert.throws(() => validateManifest(source, a07Build, source.activation.validated_from_build_ids[0],
    { verifiedManifestSha256: a07ManifestSha }), /maintenance_contract_invalid/);
  assert.throws(() => validateManifest(withCatalog(source, persistentCatalog), a07Build, null,
    { verifiedManifestSha256: a07ManifestSha }), /maintenance_contract_invalid/);
  for (const mutation of ["hash", "selector", "path"]) {
    const previous = structuredClone(source.maintenance.persistent_owner_catalog);
    const webview = previous.source_bindings.find((binding) => binding.source_id === "s0005");
    if (mutation === "hash") webview.sha256 = "d".repeat(64);
    else if (mutation === "selector") webview.selector = "json:tauri-config-without-release-version";
    else webview.path = "apps/yichen-remote-client/src-tauri/tauri.conf.json";
    assert.throws(() => validateManifest(withCatalog(source, previous), a07Build, null,
      { verifiedManifestSha256: a07ManifestSha }), /maintenance_contract_invalid/);
  }
});

test("recognizing a07 does not admit an ordinary current target even with the build on its allowlist", async () => {
  const source = await readA07();
  const target = manifest("update");
  target.activation.validated_from_build_ids = [a07Build];
  assert.equal(validateManifest(target, probe, a07Build).size, 2);
  assert.throws(() => classifyOwnerCatalogTransition(source.maintenance.persistent_owner_catalog,
    target.maintenance.persistent_owner_catalog, { sourceBuildId: a07Build, sourceManifestSha256: a07ManifestSha }),
  /owner_catalog_transition_not_admitted/);
  const previous = manifest("update"); previous.version = "0.1.1";
  const next = manifest("update"); next.version = "0.1.2";
  assert.equal(classifyOwnerCatalogTransition(previous.maintenance.persistent_owner_catalog, next.maintenance.persistent_owner_catalog), "same_contract");
});

test("historic a07 to a08 declarations are pinned to the two original endpoints", async () => {
  const source = await readA07(), archived = await readA08();
  assert.ok(validateManifest(archived, a08Build, null, { verifiedManifestSha256: a08ManifestSha }).size > 2);
  assert.deepEqual(archived.activation.validated_from_build_ids, [a07Build]);
  const before = source.maintenance.persistent_owner_catalog, after = archived.maintenance.persistent_owner_catalog;
  assert.deepEqual(before.roots, after.roots);
  const byId = new Map(before.source_bindings.map((binding) => [binding.source_id, binding]));
  assert.equal(after.source_bindings.length, before.source_bindings.length + 1);
  assert.deepEqual(after.source_bindings.filter((binding) => !isDeepStrictEqual(binding, byId.get(binding.source_id)))
    .map((binding) => binding.source_id), ["s0005", "s0071", "s0247", "s0252", "s0253", "s0303"]);
  const owners = structuredClone(before.owners);
  const oldMeme = owners.find((owner) => owner.owner === "beichen.memes").leaves.find((leaf) => leaf.leaf_id === "catalog-and-json");
  const nextMeme = after.owners.find((owner) => owner.owner === "beichen.memes").leaves.find((leaf) => leaf.leaf_id === "catalog-and-json");
  assert.equal(oldMeme.format_descriptor.kind, "unversioned_codec");
  assert.equal(nextMeme.format_descriptor.kind, "tuple");
  oldMeme.format_descriptor = nextMeme.format_descriptor;
  assert.deepEqual(owners, after.owners);
  for (const mutation of ["other-source", "other-owner", "target-webview-hash", "target-webview-selector", "target-webview-path", "target-meme-hash", "target-schema"]) {
    const target = structuredClone(after);
    if (mutation === "other-source") target.source_bindings[0].sha256 = "d".repeat(64);
    else if (mutation === "other-owner") target.owners[0].leaves[0].probe_binding.gap = "independent owner changed";
    else if (mutation === "target-webview-hash") target.source_bindings.find((binding) => binding.source_id === "s0005").sha256 = "d".repeat(64);
    else if (mutation === "target-webview-selector") target.source_bindings.find((binding) => binding.source_id === "s0005").selector = "json:document";
    else if (mutation === "target-webview-path") target.source_bindings.find((binding) => binding.source_id === "s0005").path = "apps/yichen-remote-client/src-tauri/tauri.conf.json";
    else if (mutation === "target-meme-hash") target.source_bindings.find((binding) => binding.source_id === "s0071").sha256 = "d".repeat(64);
    else target.source_bindings.find((binding) => binding.source_id === "s0303").value = 2;
    assert.throws(() => validateManifest(withCatalog(archived, target), a08Build, null,
      { verifiedManifestSha256: a08ManifestSha }), /maintenance_contract_invalid/, mutation);
  }
});

test("deferred initialization receipts are bound to classified a07 scope and cannot claim unchanged owner contracts", () => {
  const expected = { baselineBuildId: a07Build, baselineManifestSha256: a07ManifestSha, ownerCatalogTransition: deferredMemeScope };
  const journal = {
    program_only_validation: { scope: "whole_release_program_only_deferred_empty_meme_initialization", data_snapshot_unchanged: true,
      owner_contracts_unchanged: false, authenticated_owner_readback_performed: false },
    read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [],
      deferred_empty_meme_initialization: { schema_version: 1, scope: deferredMemeScope, source_build_id: a07Build,
        source_schema_version: 0, target_schema_version: 1, supported: true, block_reasons: [],
        identity_catalog: { path: "identities/catalog.json", size_bytes: 64, sha256: sha },
        libraries: [{ status: "empty_unversioned", person_id: "test_person", path: "sidecars/beichen/test_person/meme_library/catalog.sqlite3",
          schema_version: 0, item_count: 0, item_tag_count: 0, size_bytes: 4096, sha256: sha }] } },
  };
  assert.equal(validateProgramOnlyValidation(journal, expected), deferredMemeScope);
  for (const mutation of ["missing-proof", "nonzero-count", "string-count", "future-schema", "owner-unchanged", "false-old-scope"]) {
    const changed = structuredClone(journal);
    if (mutation === "missing-proof") delete changed.read_only_inspection.deferred_empty_meme_initialization;
    else if (mutation === "nonzero-count") changed.read_only_inspection.deferred_empty_meme_initialization.libraries[0].item_count = 1;
    else if (mutation === "string-count") changed.read_only_inspection.deferred_empty_meme_initialization.libraries[0].item_count = "0";
    else if (mutation === "future-schema") changed.read_only_inspection.deferred_empty_meme_initialization.libraries[0].schema_version = 1;
    else if (mutation === "owner-unchanged") changed.program_only_validation.owner_contracts_unchanged = true;
    else {
      changed.program_only_validation.scope = "whole_release_program_only_no_data_migration";
      changed.program_only_validation.owner_contracts_unchanged = true;
    }
    assert.throws(() => validateProgramOnlyValidation(changed, expected), /mismatch|invalid/, mutation);
  }
  assert.throws(() => validateProgramOnlyValidation(journal, { ...expected, ownerCatalogTransition: "same_contract" }), /invalid/);
  assert.throws(() => validateProgramOnlyValidation(journal, { ...expected, baselineManifestSha256: sha }), /invalid/);
  const normal = { program_only_validation: { scope: "whole_release_program_only_no_data_migration", data_snapshot_unchanged: true,
    owner_contracts_unchanged: true, authenticated_owner_readback_performed: false } };
  assert.equal(validateProgramOnlyValidation(normal, { ownerCatalogTransition: "same_contract" }), "same_contract");
});

test("reviewed approval source changes pin both complete endpoints and never admit future scope drift", async () => {
  const source = await readA07(), archived = await readA08();
  for (const id of ["s0247", "s0252", "s0253"]) for (const endpoint of ["previous", "target"]) {
    for (const field of ["sha256", "path", "selector", "value"]) {
      const [release, build, verifiedManifestSha256] = endpoint === "previous"
        ? [source, a07Build, a07ManifestSha] : [archived, a08Build, a08ManifestSha];
      const catalog = structuredClone(release.maintenance.persistent_owner_catalog);
      const binding = catalog.source_bindings.find((item) => item.source_id === id);
      if (field === "sha256") binding.sha256 = "d".repeat(64);
      else if (field === "path") binding.path = "core/beichen_hub/other_owner.py";
      else if (field === "selector") binding.selector = "python:module";
      else binding.value = 1;
      assert.throws(() => validateManifest(withCatalog(release, catalog), build, null, { verifiedManifestSha256 }),
        /maintenance_contract_invalid/, `${id} ${endpoint} ${field}`);
    }
  }
});

test("actual update requires complete explicit fresh/probe bindings and never accepts unknown flags", () => {
  const expected = parseArguments(argumentsFor());
  assert.equal(expected.baselineBuildId, baseline);
  assert.equal(expected.buildId, probe);
  assert.throws(() => parseArguments(argumentsFor().slice(1)), /explicit_execute_required/);
  assert.throws(() => parseArguments([...argumentsFor(), "--data-root", "anything"]), /unknown_argument/);
  assert.throws(() => parseArguments([...argumentsFor(), "--baseline-build-id", baseline]), /duplicate_argument/);
});

test("short-slot manifest and execution are explicit, without reinterpreting v1 or accepting control paths", async () => {
  assert.equal(parseArguments(argumentsFor()).startupProtocol, undefined);
  assert.equal(parseArguments([...argumentsFor(), "--short-slots"]).startupProtocol, 2);
  assert.throws(() => parseArguments([...argumentsFor(), "--short-slots", "--managed-source"]), /managed_source_arguments_invalid/);
  await assert.rejects(prepareSession({ expected: { startupProtocol: 2, sourceActivation: {} } }), /short_managed_history_required/);
  const target = manifest("update");
  target.activation.startup_protocol = 2;
  assert.throws(() => validateManifest(target, probe, baseline), /maintenance_contract_invalid/);
  assert.throws(() => validateManifest(target, probe, baseline, { protocol: 2 }), /short_launch_members_missing/);
  for (const path of ["update.bat", "maintenance.ps1"])
    target.program_files.push({ path, sha256: sha, size_bytes: 1 });
  assert.equal(validateManifest(target, probe, baseline, { protocol: 2 }).size, 4);
  target.program_files.push({ path: "check-deps.bat", sha256: sha, size_bytes: 1 });
  assert.throws(() => validateManifest(target, probe, baseline, { protocol: 2 }), /short_launch_members_missing/);
  target.program_files.push({ path: "update-deps.bat", sha256: sha, size_bytes: 1 });
  assert.equal(validateManifest(target, probe, baseline, { protocol: 2 }).size, 6);
  target.program_files.push({ path: ".r/0123456789abcdef/yichen.exe", sha256: sha, size_bytes: 1 });
  assert.throws(() => validateManifest(target, probe, baseline, { protocol: 2 }), /program_inventory_invalid/);
  assert.throws(() => releaseSlot("fixture", probe + "\n", 2), /release_slot_binding_invalid/);
  assert.throws(() => releaseSlot("fixture", probe, 3), /release_slot_binding_invalid/);
  assert.throws(() => classifyOwnerCatalogTransition(persistentCatalog, persistentCatalog,
    { sourceBuildId: baseline, sourceManifestSha256: sha, sourceProtocol: 1, targetProtocol: 2 }), /transition_not_admitted/);
  assert.throws(() => classifyOwnerCatalogTransition(persistentCatalog, persistentCatalog,
    { sourceBuildId: a09Build, sourceManifestSha256: a09ManifestSha, sourceProtocol: 2, targetProtocol: 1 }), /transition_not_admitted/);
});

test("reviewed a09 short-slot catalog pins both endpoints and rejects later drift", async () => {
  const previous = (await readA08()).maintenance.persistent_owner_catalog;
  const binding = { sourceBuildId: a09Build, sourceManifestSha256: a09ManifestSha,
    sourceProtocol: 1, targetProtocol: 2 };
  assert.equal(classifyOwnerCatalogTransition(previous, persistentCatalog, binding), "a09_20261106_short_slot_declaration");
  for (const side of ["source", "target"]) {
    const changed = structuredClone(side === "source" ? previous : persistentCatalog);
    changed.source_bindings[0].sha256 = "d".repeat(64);
    assert.throws(() => classifyOwnerCatalogTransition(side === "source" ? changed : previous,
      side === "target" ? changed : persistentCatalog, binding), /transition_not_admitted/);
  }
  for (const changed of [{ sourceBuildId: a08Build }, { sourceManifestSha256: sha },
    { sourceProtocol: 2 }, { targetProtocol: 1 }]) {
    assert.throws(() => classifyOwnerCatalogTransition(previous, persistentCatalog, { ...binding, ...changed }),
      /transition_not_admitted/);
  }
});

function shortCommitFixture(paths, { migrated = false, managed = false } = {}) {
  const source = migrated ? a09Build : baseline;
  const session = "d".repeat(64);
  const previous = { schema_version: migrated ? 1 : 2, installation_root: paths.installation, data_root: paths.data,
    base_build_id: managed ? a07Build : source, active_build_id: managed ? source : null,
    previous_build_id: managed && migrated ? a08Build : null, session_id: managed ? "e".repeat(64) : session };
  const candidate = { ...previous, schema_version: 2, active_build_id: probe, previous_build_id: previous.active_build_id, session_id: session };
  const sourceRoot = managed ? releaseSlot(paths.installation, source, previous.schema_version) : paths.installation;
  const plan = { candidate_root: paths.candidate, installation_layout: managed ? "managed_activation" : "flat_default_data" };
  const locator = { session_id: session, journal_path: resolve(paths.backup, `yichen-upgrade-${session}`, "maintenance-journal.json") };
  const expected = { startupProtocol: 2, baselineBuildId: source, baselineManifestSha256: migrated ? a09ManifestSha : sha,
    buildId: probe, manifestSha256: sha, ownerCatalogTransition: migrated ? "a09_20261106_short_slot_declaration" : "same_contract",
    ...(managed ? { sourceActivation: structuredClone(previous), sourceProgramRoot: sourceRoot, installationBaseBuildId: a07Build } : {}),
    ...(managed && migrated ? { sourceDescriptorSha256: sha } : {}) };
  const completion = { schema_version: 1, outcome: "committed", phase: "activated_without_data_migration",
    current_build_id: source, candidate_build_id: probe, active_build_id: probe, session_id: session,
    journal_path: locator.journal_path, error: null, error_code: null, application_started: true, authenticated_owner_readback_performed: false };
  const journal = { schema_version: 3, phase: completion.phase, error_code: null, inventory_sha256: sha, owner_validation: null,
    program_only_validation: { scope: migrated ? "whole_release_program_only_reviewed_a09_short_slots" : "whole_release_program_only_no_data_migration",
      data_snapshot_unchanged: true, owner_contracts_unchanged: !migrated, authenticated_owner_readback_performed: false },
    request: { session_id: session, expected_build_id: probe, installation_root: paths.installation, program_root: sourceRoot,
      data_root: paths.data, backup_root: paths.backup, candidate_root: plan.candidate_root },
    activation: { previous, candidate: structuredClone(candidate) },
    ...(migrated ? { root_handoff: { descriptor_sha256: managed ? sha : null, launcher_dacl: Array(32).fill(14) },
      read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [] } } : {}) };
  return { expected, paths, plan, locator, completion, journal, candidate };
}

test("short-slot commit binds full IDs and historical source paths without treating prior long slots as short", () => {
  const installation = resolve(".validation/short-verifier/installation");
  const paths = { installation, data: resolve(installation, "data"), backup: resolve(".validation/short-verifier/backup"),
    candidate: resolve("build/short-verifier") };
  const check = (f) => validateCommit(f.completion, f.journal, f.candidate, f.plan, f.locator, f.paths, f.expected);
  for (const spec of [{}, { managed: true }, { migrated: true }, { migrated: true, managed: true }]) {
    const f = shortCommitFixture(paths, spec);
    assert.equal(check(f), resolve(installation, ".r", probe.slice(0, 16)));
    for (const change of [
      (x) => { x.journal.schema_version = 2; },
      (x) => { x.candidate.schema_version = 1; x.journal.activation.candidate.schema_version = 1; },
      (x) => { x.candidate.active_build_id = probe.slice(0, 16) + "a".repeat(48); x.journal.activation.candidate = x.candidate; },
      (x) => { x.candidate.release_path = "arbitrary/relative"; x.journal.activation.candidate = x.candidate; },
      (x) => { x.candidate.data_root = resolve(installation, "other"); x.journal.activation.candidate = x.candidate; },
      (x) => { x.journal.activation.previous.session_id = "9".repeat(64); },
      (x) => { x.expected.managedSource = {}; },
      (x) => { if (spec.migrated) delete x.journal.root_handoff; else x.journal.root_handoff = null; },
    ]) {
      const changed = structuredClone(f); change(changed);
      assert.throws(() => check(changed), /internal_update\./);
    }
    if (spec.migrated) {
      assert.throws(() => check({ ...f, expected: { ...f.expected, baselineManifestSha256: sha } }), /short_slot_evidence_invalid/);
      if (spec.managed) {
        const changed = structuredClone(f);
        changed.expected.sourceProgramRoot = changed.journal.request.program_root = releaseSlot(installation, a09Build, 2);
        assert.throws(() => check(changed), /short_previous_slot_mismatch/);
      }
    }
  }
});

test("baseline installation is derived only from its create-only fresh evidence fixture", () => {
  const workspace = resolve("synthetic-release-workspace");
  const expected = parseArguments(argumentsFor());
  const paths = pathsFor(workspace, { ...expected, installation: resolve(workspace, ".validation/fresh/installed-baseline") });
  assert.equal(paths.data, resolve(paths.installation, "data"));
  assert.equal(paths.fixtureRoot, resolve(workspace, ".validation/fresh"));
  assert.throws(() => pathsFor(workspace, { ...expected, installation: resolve(workspace, ".validation/other") }),
    /fresh_installation_binding_invalid/);
});

test("new baseline and its dedicated probe are accepted without pretending to be legacy test packages", () => {
  assert.equal(validateManifest(manifest(), baseline, null).size, 2);
  assert.equal(validateManifest(manifest("upgrade_probe"), probe, baseline).size, 2);
  const wrong = manifest(); wrong.package_profile = "test";
  assert.throws(() => validateManifest(wrong, baseline, null), /sealed_normal_auth_candidate_required/);
  assert.throws(() => validateManifest(manifest("upgrade_probe"), probe, "d".repeat(64)), /only_a01_from_allowed/);
});

test("wrong release roles and malformed or persistent program members are refused", () => {
  const wrong = manifest(); wrong.release_role = "unknown";
  assert.throws(() => validateManifest(wrong, baseline, null), /sealed_normal_auth_candidate_required/);
  const data = manifest(); data.program_files.push({ path: "data/user.json", size_bytes: 1, sha256: sha });
  assert.throws(() => validateManifest(data, baseline, null), /program_inventory_invalid/);
});

test("both supported asset modes retain exact release role and normal authentication", () => {
  for (const role of ["baseline", "upgrade_probe"]) {
    for (const mode of ["not-staged", "embedded"]) {
      const candidate = manifest(role);
      candidate.model_assets = mode;
      const id = role === "baseline" ? baseline : probe;
      const from = role === "baseline" ? null : baseline;
      assert.equal(validateManifest(candidate, id, from).size, 2);
      for (const changed of [
        { ...candidate, package_profile: "test" },
        { ...candidate, temporary_auth_bypass_capable: true },
        ...[undefined, null, "unknown", ""].map((model_assets) => ({ ...candidate, model_assets })),
      ]) assert.throws(() => validateManifest(changed, id, from), /sealed_normal_auth_candidate_required/);
    }
  }
});

test("same-code probes must preserve the baseline asset mode", () => {
  for (const mode of ["not-staged", "embedded"]) {
    const before = { ...manifest(), model_assets: mode };
    const after = { ...manifest("upgrade_probe"), model_assets: mode };
    assert.doesNotThrow(() => validateProbeProgramPair(before, after));
    after.model_assets = mode === "embedded" ? "not-staged" : "embedded";
    assert.throws(() => validateProbeProgramPair(before, after), /same_version_same_code_probe_required/);
    after.model_assets = mode;
    after.version = "0.3.0";
    assert.throws(() => validateProbeProgramPair(before, after), /same_version_same_code_probe_required/);
    after.version = before.version;
    after.program_files = [{ ...after.program_files[0], sha256: "d".repeat(64) }, after.program_files[1]];
    assert.throws(() => validateProbeProgramPair(before, after), /same_version_same_code_probe_required/);
  }
});

test("all nine persistent owners are mandatory and historical or incomplete eight-family declarations cannot form a new baseline", () => {
  for (const mutation of ["legacy", "unknown", "reordered", "boolean", "missing", "missing_metadata"]) {
    const candidate = manifest();
    const matrix = candidate.maintenance.sidecar_schema_matrix;
    if (mutation === "legacy") matrix.schema_version = 1;
    else if (mutation === "unknown") matrix.families.find((family) => family.owner === "yichen.notebook").engine = "json";
    else if (mutation === "reordered") matrix.families.reverse();
    else if (mutation === "boolean") matrix.families[3].target_version = true;
    else if (mutation === "missing_metadata") matrix.families = matrix.families.filter((family) => family.owner !== "yichen.component_instance_metadata");
    else matrix.families.pop();
    assert.throws(() => validateManifest(candidate, baseline, null), /maintenance_contract_invalid/, mutation);
  }
});

test("native transport failures remain sanitized and Unknown never turns into success", () => {
  assert.deepEqual(safeFailure({ gateCode: "internal_update.observation_unknown" }), { code: "internal_update.observation_unknown" });
  assert.equal(safeFailure(new Error("private-token-should-not-appear")).code, "internal_update.unclassified_failure");
});

test("support one and two never inherit the catalog or gain program-only admission", () => {
  for (const version of [1, 2]) {
    const candidate = manifest(); candidate.maintenance.schema_version = version;
    delete candidate.maintenance.persistent_owner_catalog;
    if (version === 1) delete candidate.maintenance.sidecar_schema_matrix;
    assert.throws(() => validateManifest(candidate, baseline, null), /maintenance_contract_invalid/);
  }
});

test("typed catalog rejects every leaf omission and each external dependency omission", () => {
  assert.equal(validPersistentOwnerCatalog(persistentCatalog), true);
  for (let ownerIndex = 0; ownerIndex < persistentCatalog.owners.length; ownerIndex++) {
    const owner = persistentCatalog.owners[ownerIndex];
    for (let leafIndex = 0; leafIndex < owner.leaves.length; leafIndex++) {
      const catalog = structuredClone(persistentCatalog);
      catalog.owners[ownerIndex].leaves.splice(leafIndex, 1);
      assert.equal(validPersistentOwnerCatalog(catalog), false, `${owner.owner}/${owner.leaves[leafIndex].leaf_id}`);
      if (owner.leaves[leafIndex].dependencies.length) {
        const missingDependency = structuredClone(persistentCatalog);
        missingDependency.owners[ownerIndex].leaves[leafIndex].dependencies.pop();
        assert.equal(validPersistentOwnerCatalog(missingDependency), false, "external and parent dependencies cannot be omitted");
      }
    }
  }
});

test("typed catalog uses real component document namespaces without widening other paths", () => {
  const container = (catalog) => catalog.owners.find((owner) => owner.owner === "yichen.component_user_data")
    .leaves.find((leaf) => leaf.leaf_id === "document-container");
  const prefix = "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/";
  const expected = ["chunks/{hash}.bin", "head-0.json", "head-1.json"].map((suffix) => prefix + suffix);
  assert.deepEqual(container(persistentCatalog).root_binding.paths, expected);
  assert.equal(validPersistentOwnerCatalog(persistentCatalog), true);
  for (const path of [prefix + "head-a.json", prefix + "{file}", prefix + "{namespace}/head-0.json",
    prefix.replace("{namespace}", "{namespace_digest}") + "head-0.json", "other-root/{namespace}/head-0.json"]) {
    const changed = structuredClone(persistentCatalog);
    container(changed).root_binding.paths = [path];
    assert.equal(validPersistentOwnerCatalog(changed), false, path);
  }
  const changedRoot = structuredClone(persistentCatalog);
  changedRoot.roots[0].path_template = "{namespace}";
  assert.equal(validPersistentOwnerCatalog(changedRoot), false);
});

test("typed catalog keeps integer and literal versions distinct and refuses guessed codecs and root drift", () => {
  const leaf = (catalog, owner, id) => catalog.owners.find((item) => item.owner === owner).leaves.find((item) => item.leaf_id === id);
  for (const mutation of ["boolean", "string_coercion", "transaction_21", "fake_one", "nested_body", "root", "root_path", "physical_root_template", "physical_root_sources", "preservation", "selector", "unknown", "reordered", "duplicate", "parent", "admission"]) {
    const catalog = structuredClone(persistentCatalog);
    const first = catalog.owners[0].leaves[0];
    if (mutation === "boolean") catalog.schema_version = true;
    else if (mutation === "string_coercion") leaf(catalog, "yichen.llm_workbench", "transactions").format_descriptor.read_versions = [20, 21];
    else if (mutation === "transaction_21") {
      const descriptor = leaf(catalog, "yichen.llm_workbench", "transactions").format_descriptor;
      descriptor.read_versions = descriptor.write_versions = ["2.0"];
    } else if (mutation === "fake_one") {
      const target = leaf(catalog, "beichen.memes", "catalog-and-json");
      target.format_descriptor = { kind: "integer", read_versions: [1], write_versions: [1], source_bindings: target.codec_bindings };
    } else if (mutation === "nested_body") leaf(catalog, "yichen.notebook", "body-codecs").format_descriptor.fields.pop();
    else if (mutation === "root") first.root_binding.root_id = "DATA";
    else if (mutation === "root_path") first.root_binding.paths = ["other.json"];
    else if (mutation === "physical_root_template") catalog.roots[0].path_template = "other-controlled-root";
    else if (mutation === "physical_root_sources") {
      assert.notDeepEqual(catalog.roots[0].construction_sources, catalog.roots[1].construction_sources);
      [catalog.roots[0].construction_sources, catalog.roots[1].construction_sources]
        = [catalog.roots[1].construction_sources, catalog.roots[0].construction_sources];
    } else if (mutation === "preservation") first.preservation = "historical_readonly";
    else if (mutation === "selector") catalog.source_bindings[0].selector = "rust:guess:VERSION";
    else if (mutation === "unknown") first.unexpected = true;
    else if (mutation === "reordered") catalog.owners.reverse();
    else if (mutation === "duplicate") catalog.owners[0].leaves.push(structuredClone(first));
    else if (mutation === "parent") first.parent = "missing";
    else if (mutation === "admission") leaf(catalog, "beichen.settings", "vision").admission_status = "same_contract_only";
    assert.equal(validPersistentOwnerCatalog(catalog), false, mutation);
  }
});

test("typed catalog rejects cross-leaf source swaps even when every legal source remains present", () => {
  for (const binding of ["writer_bindings", "reader_bindings", "codec_bindings", "probe_readers", "integer_format", "literal_format", "nested_format"]) {
    const catalog = structuredClone(persistentCatalog);
    const leaf = (owner, id) => catalog.owners.find((entry) => entry.owner === owner).leaves.find((entry) => entry.leaf_id === id);
    let first = leaf("beichen.formal_artifact", "lifecycle");
    let second = leaf("beichen.formal_artifact", "tool-results");
    let field = binding;
    if (binding === "probe_readers") {
      [first, second] = [first.probe_binding, second.probe_binding];
      field = "reader_bindings";
    } else if (binding.endsWith("_format")) {
      if (binding === "literal_format") [first, second] = [leaf("beichen.experience", "shutdown-proof"), leaf("beichen.settings", "napcat")];
      else if (binding === "nested_format") first = leaf("yichen.notebook", "body-codecs");
      [first, second] = [first.format_descriptor, second.format_descriptor];
      if (binding === "nested_format") first = first.fields[0].descriptor;
      field = "source_bindings";
    }
    assert.notDeepEqual(first[field], second[field], binding);
    [first[field], second[field]] = [second[field], first[field]];
    assert.deepEqual(catalog.source_bindings, persistentCatalog.source_bindings);
    assert.equal(validPersistentOwnerCatalog(catalog), false, binding);
    const candidate = manifest(); candidate.maintenance.persistent_owner_catalog = catalog;
    assert.throws(() => validateManifest(candidate, baseline, null), /maintenance_contract_invalid/, binding);
  }
});

test("unadmitted tool-local state is refused only as program payload, not silently cleared", () => {
  const candidate = manifest();
  candidate.program_files.push({ path: "runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime/settings.json", size_bytes: 1, sha256: sha });
  assert.throws(() => validateManifest(candidate, baseline, null), /program_inventory_invalid/);
});

test("owner hook responses must be normal-auth passed evidence bound to the exact phase", () => {
  const before = { kind: "internal_release_owner_readback", schema_version: 1, phase: "before_upgrade", status: "passed", auth_mode: "normal", same_data_root_required: true };
  const after = { kind: "internal_release_owner_readback", schema_version: 1, phase: "after_upgrade", status: "passed", auth_mode: "normal", same_person_device_and_data_root: true };
  assert.equal(validateOwnerReadbackResult(before, "before_upgrade"), before);
  assert.equal(validateOwnerReadbackResult(after, "after_upgrade"), after);
  for (const changed of [{ ...before, status: "unknown" }, { ...before, auth_mode: "temporary" }, { ...before, same_data_root_required: false },
    { ...before, phase: "after_upgrade" }, { ...before, kind: "file_digest_only" }])
    assert.throws(() => validateOwnerReadbackResult(changed, "before_upgrade"), /owner_readback_incomplete/);
});

test("catalog text limits use native UTF-8 bytes rather than JavaScript character count", () => {
  const catalog = structuredClone(persistentCatalog);
  catalog.owners[0].leaves[0].probe_binding.gap = "\u754c".repeat(200);
  assert.equal(validPersistentOwnerCatalog(catalog), false);
});

test("normal lifecycle is reused and owner hooks bracket the same identity across the original update", async () => {
  const source = await readFile(new URL("./verify-internal-release-update.mjs", import.meta.url), "utf8");
  assert.ok(source.includes('import("../verify/native-session.mjs")'));
  assert.ok(!source.includes(".validation/r14") && !source.includes("06af2f50"));
  const seed = seedOwners.toString();
  const update = startUpdateAndCloseBaseline.toString();
  const readback = readbackAndCloseProbe.toString();
  const before = seed.indexOf("context.hooks.beforeUpgrade(ownerContext(context))");
  assert.ok(before >= 0 && seed.indexOf('context.phase = "owners_seeded"') > before);
  const guard = update.indexOf('enterPhase(context, "owners_seeded", "original_update_attempted")');
  assert.ok(guard >= 0 && update.indexOf("await startObservedUpdateInstaller(context") > guard);
  assert.ok(seed.indexOf("await preflightInstallerEligibility(context)") < before);
  assert.ok(readback.includes('enterPhase(context, "committed", "probe_login_and_readback_attempted")'));
  const login = readback.indexOf('"identity_login", "identity.login"');
  const ownerBinding = readback.indexOf("internal_update.original_device_login_failed");
  const after = readback.indexOf("context.hooks.afterUpgrade(ownerContext(context))");
  assert.ok(login >= 0 && ownerBinding > login && after > ownerBinding);
  const orchestration = execute.toString();
  const phases = ["seedOwners", "startUpdateAndCloseBaseline", "observeCommit", "readbackAndCloseProbe"]
    .map(name => orchestration.indexOf("await " + name + "(context)"));
  assert.ok(phases.every((position, index) => position >= 0 && (index === 0 || position > phases[index - 1])));
  assert.ok(source.includes("application_version_transition_validated = loaded[0].version !== loaded[1].version"));
});

test("staged owner read failure retains original password, peer and owned object without repeating identity or starting update", async () => {
  const fixture = await mkdtemp(join(tmpdir(), "internal-owner-staged-context-"));
  try {
    const workspace = resolve(fixture, "workspace"), root = resolve(workspace, ".validation/update");
    const installation = resolve(workspace, ".validation/fresh/installed-baseline"), data = resolve(installation, "data");
    await mkdir(root, { recursive: true }); await mkdir(data, { recursive: true });
    const person = "1".repeat(64), device = "2".repeat(32), account = "synthetic-context-fixture";
    const password = "Synthetic-InMemory-Context-Fixture";
    const report = { commands: [], processes: [], checks: [], counters: { path_lstat_calls: 0, path_realpath_calls: 0,
      native_calls: 0, original_update_attempts: 0 } };
    const owned = { row: { pid: 1234 } }, peer = { childRecord: owned, record: report };
    const commands = [];
    const context = { prepared: true, phase: "prepared", account, passphrase: password,
      paths: { workspace, root, installation, data }, report, expected: { baselineBuildId: baseline, buildId: probe },
      installerEligibility: { status: "passed", candidate_build_id: probe },
      environment: () => ({ TEMP: fixture, TMP: fixture }), persistProgress: async () => {},
      native: { availablePort: async () => 12345, startOwned: () => owned, connectNative: async () => peer },
      check: async (_name, work) => work(),
      hooks: { beforeUpgrade: async (hook) => {
        assert.equal(hook.peer, peer); assert.equal(hook.report, report); assert.equal(hook.identity.person_id, person);
        hook.ownerState = { kind: "retained_private_owner_fixture_state" };
        await hook.call("beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false });
      } } };
    context.call = async (_name, command, payload) => {
      commands.push(command);
      if (command === "identity.auth_status") return { phase: "locked", identity_count: 0 };
      if (command === "identity.create") {
        assert.equal(payload.passphrase, password); assert.equal(payload.account_name, account);
        const path = resolve(data, "identities", person, "formal.yid");
        await mkdir(dirname(path), { recursive: true }); await writeFile(path, Buffer.from("synthetic-yid-fixture"));
        return { package_location: path, device_created: true, status: { phase: "backup_confirmation_required", person_id: person, device_id: device } };
      }
      if (command === "identity.confirm_backup") return { status: { phase: "authenticated", session_kind: "formal_device", person_id: person, device_id: device } };
      if (command === "desktop.version_maintenance") return { release: { build_id: baseline }, program_root: installation,
        installation_root: installation, data_root: data, pending: null };
      assert.equal(command, "beichen.frontend_embed_info");
      throw Object.assign(new Error("beichen.frontend_embed_info: beichen.not_ready"), { semantic: true, commandBindingValid: false });
    };
    await startAndRegisterBaseline(context);
    assert.equal(context.phase, "baseline_registered");
    await assert.rejects(seedOwners(context), /beichen\.not_ready/);
    assert.equal(context.account, account); assert.equal(context.passphrase, password);
    assert.equal(context.peer, peer); assert.equal(context.baselineOwned, owned);
    assert.deepEqual(context.ownerHookContext.ownerState, { kind: "retained_private_owner_fixture_state" });
    assert.equal(context.original.person_id, person); assert.equal(context.original.device_id, device);
    assert.equal(commands.filter((value) => value === "identity.create").length, 1);
    assert.equal(report.counters.original_update_attempts, 0); assert.equal(context.update, undefined);
    assert.ok(!JSON.stringify(report).includes(password)); assert.equal(report.synthetic_identity.password_persisted, false);
    await assert.rejects(startAndRegisterBaseline(context), /phase_already_attempted_no_replay/);
    await assert.rejects(seedOwners(context), /phase_already_attempted_no_replay/);
    await assert.rejects(startUpdateAndCloseBaseline(context), /phase_already_attempted_no_replay/);
    assert.equal(commands.filter((value) => value === "identity.create").length, 1);
  } finally {
    assert.equal(dirname(resolve(fixture)), resolve(tmpdir()));
    assert.ok(resolve(fixture).startsWith(join(resolve(tmpdir()), "internal-owner-staged-context-")));
    await rm(fixture, { recursive: true, force: true });
  }
});

function failureCleanupFixture() {
  const installation = resolve(".validation/synthetic-cleanup-fixture/installed-baseline");
  const executable = resolve(installation, "yichen.exe"), data = resolve(installation, "data");
  const actions = [], original = { person_id: "1".repeat(64), device_id: "2".repeat(32) };
  const report = { status: "HOLD_failed_or_unknown_no_replay", failure: { code: "internal_update.owner_hook_failed" },
    counters: { original_update_attempts: 0 } };
  const owned = { row: { pid: 1234, executable }, child: { pid: 1234, spawnfile: executable } };
  let connected = true;
  const peer = { childRecord: owned, exitRequested: false, record: report, browser: {
    isConnected: () => connected, close: async () => { actions.push("disconnect_cdp"); connected = false; } } };
  const complete = { complete: true, timed_out: false, missing_facts: [], child_exit: { code: 0, signal: null }, child_close: { code: 0, signal: null } };
  const context = { paths: { root: resolve(".validation/synthetic-cleanup-evidence"), installation, data }, report, original,
    expected: { baselineBuildId: baseline }, baselineOwned: owned, peer,
    call: async (_name, command) => {
      actions.push(command);
      if (command === "identity.auth_status") return { ...original, phase: "authenticated", session_kind: "formal_device" };
      assert.equal(command, "desktop.version_maintenance");
      return { release: { build_id: baseline }, program_root: installation, installation_root: installation, data_root: data, pending: null };
    }, native: {
      normalExit: async (actualPeer, evidence, label) => {
        actions.push("normal_exit_once"); assert.equal(actualPeer, peer); assert.equal(evidence, context.paths.root);
        assert.equal(label, "failed-before-update-baseline"); assert.equal(peer.exitRequested, false);
        peer.exitRequested = true; owned.row.exit = { code: 0, signal: null };
        peer.record.natural_exit = { code: 0, signal: null };
        peer.record.exit_acknowledgement = { kind: "acknowledged", accepted: true };
      }, waitForOwnedCompletion: async (actual, options) => {
        actions.push("observe_original_output"); assert.equal(actual, owned); assert.equal(options.timeoutMs, 30000); return complete;
      } } };
  return { context, actions, owned, peer, complete };
}

async function failureUiFixture(t) {
  const f = failureCleanupFixture(), root = await mkdtemp(join(tmpdir(), "internal-failure-ui-"));
  t.after(async () => {
    assert.equal(dirname(resolve(root)), resolve(tmpdir()));
    assert.ok(basename(root).startsWith("internal-failure-ui-"));
    await rm(root, { recursive: true, force: true });
  });
  f.context.paths.root = root; f.context.verifierCdpPeers = new Set([f.peer]);
  const frames = [1, 2].map(() => ({ locator: selector => ({ selector }) }));
  f.peer.page = { isClosed: () => false, frames: () => frames,
    evaluate: async action => {
      f.actions.push("ui_metadata");
      return runInNewContext(`(${action.toString()})()`, {
        location: new URL("http://127.0.0.1:1234/settings?private-key=DO-NOT-EXPORT#access_token=DO-NOT-EXPORT"),
        document: { title: "Synthetic test view", hidden: false, querySelectorAll: selector => selector === "[role]"
          ? [{ getAttribute: () => "alert" }] : [{ getAttribute: () => "speech.inference_timed_out" }] },
      });
    }, screenshot: async options => {
      f.actions.push("ui_screenshot"); assert.equal(options.type, "png"); assert.equal(options.timeout, 5000);
      assert.equal(options.path, undefined); assert.equal(options.mask.length, 2);
      assert.ok(options.mask.every(mask => mask.selector.includes("input") && mask.selector.includes(".conversation-module")));
      return Buffer.from("synthetic screenshot, not a rendered visual verdict");
    } };
  return f;
}

test("failure UI capture is once before owned cleanup and excludes URL secrets and DOM bodies", async t => {
  const f = await failureUiFixture(t), original = structuredClone(f.context.report.failure);
  const first = await captureFailureUiOnce(f.context);
  assert.equal(first.status, "captured"); assert.equal(first.screenshot_attempts, 1);
  assert.equal(first.page.origin, "http://127.0.0.1:1234"); assert.equal(first.page.path, "/settings");
  const receipt = await readFile(resolve(f.context.paths.root, "failure-ui.json"), "utf8");
  assert.ok(!receipt.includes("DO-NOT-EXPORT") && !receipt.includes("private-key") && !receipt.includes("access_token"));
  assert.equal(await captureFailureUiOnce(f.context), first);
  await closeUnstartedUpdateBaselineAfterFailure(f.context);
  assert.ok(f.actions.indexOf("ui_screenshot") < f.actions.indexOf("normal_exit_once"));
  assert.equal(f.actions.filter(action => action === "ui_screenshot").length, 1);
  assert.deepEqual(f.context.report.failure, original); assert.equal(f.context.report.status, "HOLD_failed_or_unknown_no_replay");
  const source = execute.toString();
  assert.ok(source.indexOf("await captureFailureUiOnce(context)") < source.indexOf("await capturePublicCredentialRefsOnce(context)"));
  assert.ok(source.indexOf("await captureFailureUiOnce(context)") < source.indexOf("await closeUnstartedUpdateBaselineAfterFailure(context)"));
});

test("failure UI screenshot or receipt failure cannot block normal cleanup or replace original HOLD", async t => {
  for (const mode of ["screenshot", "receipt"]) {
    const f = await failureUiFixture(t), original = structuredClone(f.context.report.failure);
    if (mode === "screenshot") f.peer.page.screenshot = async () => { f.actions.push("ui_screenshot"); throw new Error("private capture failure"); };
    else await writeFile(resolve(f.context.paths.root, "failure-ui.json"), "existing evidence", { flag: "wx" });
    const result = await captureFailureUiOnce(f.context);
    assert.equal(result.status, mode === "screenshot" ? "capture_failed" : "captured");
    if (mode === "receipt") {
      assert.equal(result.receipt_write_failed, true);
      assert.equal(await readFile(resolve(f.context.paths.root, "failure-ui.json"), "utf8"), "existing evidence");
    }
    await closeUnstartedUpdateBaselineAfterFailure(f.context);
    assert.ok(f.actions.includes("normal_exit_once")); assert.deepEqual(f.context.report.failure, original);
    assert.equal(f.context.report.status, "HOLD_failed_or_unknown_no_replay");
    assert.ok(!JSON.stringify(f.context.report).includes("private capture failure"));
  }
});

test("failure UI unavailable or foreign WebView is recorded rather than manufacturing a screenshot", async t => {
  for (const mode of ["missing", "foreign", "closed"]) {
    const f = await failureUiFixture(t);
    if (mode === "missing") f.context.peer = null;
    else if (mode === "foreign") f.context.verifierCdpPeers.clear();
    else f.peer.page.isClosed = () => true;
    const result = await captureFailureUiOnce(f.context);
    assert.equal(result.status, "not_available"); assert.equal(result.screenshot_attempts, 0);
    assert.ok(!f.actions.includes("ui_screenshot"));
    assert.equal(JSON.parse(await readFile(resolve(f.context.paths.root, "failure-ui.json"), "utf8")).status, "not_available");
  }
});

async function readOnlyAppendFixture(t, tasks = []) {
  const f = await failureUiFixture(t), base = f.context.call, workspace_id = "a".repeat(32);
  f.context.persistProgress = async () => {};
  f.context.call = async (name, command, payload) => {
    if (command === "identity.auth_status") return { ...await base(name, command, payload), personal_workspace_id: workspace_id };
    if (command === "standard_task.list") {
      f.actions.push(command);
      assert.deepEqual(payload, { workspace_id, request: { schema_version: 1, provider_id: null, type_id: null, limit: 100 } });
      return { schema_version: 1, tasks, providers: [] };
    }
    if (command === "standard_task.get") {
      f.actions.push(command);
      assert.deepEqual(payload, { workspace_id, request: { schema_version: 1, provider_id: tasks[0].provider_id,
        type_id: tasks[0].type_id, task_ref: tasks[0].task_ref, owner_locator: tasks[0].owner_locator } });
      return tasks[0];
    }
    return base(name, command, payload);
  };
  return f;
}

test("public credential observation captures only the bound public row once before failure cleanup", async t => {
  const f = await readOnlyAppendFixture(t), original = structuredClone(f.context.report.failure);
  let pageCalls = 0;
  f.peer.page.evaluate = async (_fn, args) => {
    assert.equal(args.command, "governance_settings_page");
    assert.deepEqual(args.payload, { dataset: "external_core_admins", limit: 100, offset: 0 }); pageCalls++;
    return { result: { offset: 0, total: 1, records: [{ credential_record_id: `gcred${"d".repeat(32)}`, credential_revision: 1,
      identity_person_id: "public-principal", person_id: "public-person", status: "active", credential_state: "ready",
      password: "DO-NOT-EXPORT", value: "DO-NOT-EXPORT", title: "DO-NOT-EXPORT" }] } };
  };
  const record = await capturePublicCredentialRefsOnce(f.context);
  assert.equal(record.status, "captured"); assert.equal(record.complete, true); assert.equal(record.entries.length, 1);
  assert.equal(record.binding.data_root, f.context.paths.data); assert.equal(record.binding.person_id, f.context.original.person_id);
  assert.equal(record.entries[0].protected_secret_ref, `beichengovernance.gcred${"d".repeat(32)}.1`);
  assert.ok(!JSON.stringify(f.context.report).includes("DO-NOT-EXPORT"));
  assert.equal(await capturePublicCredentialRefsOnce(f.context), record); assert.equal(pageCalls, 1);
  await closeUnstartedUpdateBaselineAfterFailure(f.context);
  assert.deepEqual(f.context.report.failure, original); assert.equal(f.context.report.status, "HOLD_failed_or_unknown_no_replay");
  const code = execute.toString();
  assert.ok(code.indexOf("await capturePublicCredentialRefsOnce(context)") < code.indexOf("await closeUnstartedUpdateBaselineAfterFailure(context)"));
});

test("public credential unavailable invalid or incomplete projection cannot change the business verdict", async t => {
  for (const mode of ["missing", "invalid", "incomplete"]) {
    const f = await readOnlyAppendFixture(t), original = structuredClone(f.context.report.failure);
    if (mode === "missing") f.peer.page.evaluate = async () => ({ rejected: true, code: "governance.unavailable" });
    else f.peer.page.evaluate = async () => ({ result: { offset: 0, total: mode === "incomplete" ? 1 : 1,
      records: mode === "incomplete" ? [] : [{ credential_record_id: "arbitrary", credential_revision: 1 }] } });
    const result = await capturePublicCredentialRefsOnce(f.context);
    assert.equal(result.complete, false);
    assert.equal(result.status, mode === "incomplete" ? "page_incomplete_not_proven" : "observation_failed");
    assert.deepEqual(f.context.report.failure, original);
  }
});

test("post-upgrade task observation uses one original reference get and retains no task body or title", async t => {
  const task = { schema_version: 1, provider_id: "owner.provider", type_id: "owner.type", task_ref: "original-task-private-ref",
    owner_locator: "original-private-locator", workspace_id: "a".repeat(32), state: "completed", title: "DO-NOT-EXPORT", owner_detail: { body: "DO-NOT-EXPORT" } };
  const f = await readOnlyAppendFixture(t, [task]), original = structuredClone(f.context.report.failure);
  const record = await observeStandardTaskReadOnce(f.context);
  assert.equal(record.status, "passed_nonempty_read"); assert.equal(record.list_attempts, 1); assert.equal(record.get_attempts, 1);
  assert.equal(record.task.state, "completed"); assert.match(record.task.reference_sha256, /^[a-f0-9]{64}$/);
  assert.ok(!JSON.stringify(f.context.report).includes("DO-NOT-EXPORT") && !JSON.stringify(f.context.report).includes(task.task_ref));
  await observeStandardTaskReadOnce(f.context);
  assert.equal(f.actions.filter(action => action === "standard_task.list").length, 1);
  assert.equal(f.actions.filter(action => action === "standard_task.get").length, 1);
  assert.deepEqual(f.context.report.failure, original);
  assert.ok(readbackAndCloseProbe.toString().indexOf("await observeStandardTaskReadOnce(context)") < readbackAndCloseProbe.toString().indexOf("return closeReadbackProbe(context)"));
});

test("post-upgrade task empty or rejected list remains a separate nonfatal observation without task seeding", async t => {
  for (const mode of ["empty", "rejected"]) {
    const f = await readOnlyAppendFixture(t), original = structuredClone(f.context.report.failure);
    if (mode === "rejected") {
      const base = f.context.call;
      f.context.call = async (...args) => { if (args[1] === "standard_task.list") throw new Error("standard_task.list: standard_task.unavailable"); return base(...args); };
    }
    const record = await observeStandardTaskReadOnce(f.context);
    assert.equal(record.status, mode === "empty" ? "empty_not_proven" : "observation_failed"); assert.equal(record.get_attempts, 0);
    assert.equal(record.business_writes_dispatched, 0); assert.deepEqual(f.context.report.failure, original);
  }
});

test("post-upgrade task failure isolation observes a bound baseline after unrelated failure without claiming upgraded evidence", async t => {
  const f = await readOnlyAppendFixture(t), original = structuredClone(f.context.report.failure);
  f.context.phase = "owner_seed_attempted";
  const record = await observeStandardTaskReadOnce(f.context);
  assert.equal(record.observed_phase, "owner_seed_attempted"); assert.equal(record.observation_scope, "baseline");
  assert.equal(record.upgrade_acceptance_claimed, false); assert.equal(record.status, "empty_not_proven");
  assert.deepEqual(f.context.report.failure, original); assert.equal(f.context.report.status, "HOLD_failed_or_unknown_no_replay");
  await observeStandardTaskReadOnce(f.context);
  assert.equal(f.actions.filter(action => action === "standard_task.list").length, 1);
  const source = execute.toString();
  assert.ok(source.indexOf("await captureFailureUiOnce(context)") < source.indexOf("await capturePublicCredentialRefsOnce(context)"));
  assert.ok(source.indexOf("await capturePublicCredentialRefsOnce(context)") < source.indexOf("await observeStandardTaskReadOnce(context)"));
  assert.ok(source.indexOf("await observeStandardTaskReadOnce(context)") < source.indexOf("await closeUnstartedUpdateBaselineAfterFailure(context)"));
});

test("pre-update failure closes only the exact owned authenticated baseline once and retains the original HOLD", async () => {
  const fixture = failureCleanupFixture(), originalFailure = structuredClone(fixture.context.report.failure);
  const cleanup = await closeUnstartedUpdateBaselineAfterFailure(fixture.context);
  assert.equal(cleanup.status, "completed"); assert.equal(cleanup.cdp_disconnected, true);
  assert.equal(fixture.context.report.status, "HOLD_failed_or_unknown_no_replay");
  assert.deepEqual(fixture.context.report.failure, originalFailure);
  assert.deepEqual(fixture.actions, ["identity.auth_status", "desktop.version_maintenance", "normal_exit_once", "observe_original_output", "disconnect_cdp"]);
  assert.equal(cleanup.forced_termination, false); assert.equal(cleanup.replayed_business_actions, false);
  await closeUnstartedUpdateBaselineAfterFailure(fixture.context);
  assert.equal(fixture.actions.filter((action) => action === "normal_exit_once").length, 1);
  const code = execute.toString();
  assert.ok(code.indexOf('context.report.status = "HOLD_failed_or_unknown_no_replay"') < code.indexOf("await closeUnstartedUpdateBaselineAfterFailure(context)"));
  assert.ok(code.indexOf("await closeUnstartedUpdateBaselineAfterFailure(context)") < code.indexOf("await finalizeSession(context)"));
});

test("failure cleanup does not control an unproven process or any started or unknown upgrade", async () => {
  for (const change of [
    (context) => { context.report.status = "passed"; },
    (context) => { context.report.counters.original_update_attempts = 1; },
    (context) => { delete context.report.counters.original_update_attempts; },
    (context) => { context.update = {}; }, (context) => { context.peer = null; },
    (context) => { context.peer.childRecord = {}; }, (context) => { context.baselineOwned.child.pid++; },
    (context) => { context.baselineOwned.child.spawnfile = resolve(".validation/unowned/yichen.exe"); },
    (context) => { context.baselineOwned.row.spawn_error = true; },
  ]) {
    const fixture = failureCleanupFixture(); change(fixture.context);
    assert.equal((await closeUnstartedUpdateBaselineAfterFailure(fixture.context)).status, "not_attempted");
    assert.deepEqual(fixture.actions, []);
  }
});

test("cleanup owner or installation mismatch prevents exit and only disconnects the verifier transport", async () => {
  for (const change of [
    (command, value) => { if (command === "identity.auth_status") value.person_id = "3".repeat(64); },
    (command, value) => { if (command === "desktop.version_maintenance") value.data_root = resolve(".validation/unowned/data"); },
    (command, value) => { if (command === "desktop.version_maintenance") value.release.build_id = probe; },
    (command, value) => { if (command === "desktop.version_maintenance") value.pending = {}; },
  ]) {
    const fixture = failureCleanupFixture(), originalCall = fixture.context.call;
    fixture.context.call = async (name, command, payload) => { const value = await originalCall(name, command, payload); change(command, value); return value; };
    const cleanup = await closeUnstartedUpdateBaselineAfterFailure(fixture.context);
    assert.equal(cleanup.status, "HOLD_cleanup_failed_or_unknown_no_replay"); assert.equal(cleanup.cdp_disconnected, true);
    assert.ok(!fixture.actions.includes("normal_exit_once")); assert.equal(fixture.actions.at(-1), "disconnect_cdp");
  }
});

test("cleanup refusal, exit uncertainty or incomplete output remains HOLD with no exit retry or forced fallback", async () => {
  for (const failure of ["refused", "uncertain", "incomplete", "disconnect"]) {
    const fixture = failureCleanupFixture();
    if (["refused", "uncertain"].includes(failure)) fixture.context.native.normalExit = async () => {
      fixture.actions.push("normal_exit_once"); fixture.peer.exitRequested = true;
      throw Object.assign(new Error(failure === "refused" ? "desktop.exit_confirm: desktop.exit_refused" : "exit outcome unknown"),
        { semantic: failure === "refused", commandBindingValid: failure === "refused" });
    };
    if (failure === "incomplete") fixture.complete.complete = false;
    if (failure === "disconnect") fixture.peer.browser.close = async () => { fixture.actions.push("disconnect_cdp"); throw new Error("transport failed"); };
    const cleanup = await closeUnstartedUpdateBaselineAfterFailure(fixture.context), count = fixture.actions.length;
    assert.equal(cleanup.status, "HOLD_cleanup_failed_or_unknown_no_replay");
    assert.equal(fixture.context.report.status, "HOLD_failed_or_unknown_no_replay");
    assert.equal(fixture.context.report.failure.code, "internal_update.owner_hook_failed");
    await closeUnstartedUpdateBaselineAfterFailure(fixture.context);
    assert.equal(fixture.actions.length, count); assert.equal(cleanup.forced_termination, false);
  }
  const previousExit = failureCleanupFixture(); previousExit.peer.exitRequested = true;
  assert.equal((await closeUnstartedUpdateBaselineAfterFailure(previousExit.context)).status, "HOLD_cleanup_failed_or_unknown_no_replay");
  assert.deepEqual(previousExit.actions, ["disconnect_cdp"]);
});

test("already observed normal baseline exit is finalized without sending another exit command", async () => {
  const fixture = failureCleanupFixture(); fixture.owned.row.exit = { code: 0, signal: null };
  const cleanup = await closeUnstartedUpdateBaselineAfterFailure(fixture.context);
  assert.equal(cleanup.status, "completed"); assert.equal(cleanup.exit_was_already_observed, true);
  assert.deepEqual(fixture.actions, ["observe_original_output", "disconnect_cdp"]);
  assert.deepEqual(safeFailure(new Error("owner_readback.before_failed_no_replay")), {
    code: "internal_update.owner_hook_failed", owner_code: "owner_readback.before_failed_no_replay" });
});

async function reliabilityFixture(t, { evidenceName = "update" } = {}) {
  const base = resolve(import.meta.dirname, "../../.validation");
  await mkdir(base, { recursive: true });
  assert.equal((await lstat(base)).isSymbolicLink(), false);
  const workspace = await mkdtemp(resolve(base, "verifier-reliability-"));
  const identity = await lstat(workspace);
  t.after(async () => {
    assert.equal(dirname(workspace), base);
    assert.match(basename(workspace), /^verifier-reliability-[A-Za-z0-9]+$/);
    assert.equal(relative(workspace, await realpath(workspace)), "");
    const actual = await lstat(workspace);
    assert.equal(actual.isSymbolicLink(), false); assert.equal(actual.ino, identity.ino); assert.equal(actual.dev, identity.dev);
    await rm(workspace, { recursive: true });
  });
  const root = resolve(workspace, ".validation", evidenceName), fixtureRoot = resolve(workspace, ".validation/fresh");
  const installation = resolve(fixtureRoot, "installed-baseline"), candidate = resolve(workspace, "build/candidate");
  const installer = resolve(workspace, "build/setup.exe"), backup = resolve(root, "backup");
  const paths = { workspace, root, fixtureRoot, installation, candidate, installer, backup, data: resolve(installation, "data"),
    receipt: resolve(backup, "installer-preview.json"), result: resolve(backup, "installer-result.json"), started: resolve(backup, "installer-result.started.json") };
  for (const path of [root, paths.data, resolve(candidate, "runtime/maintenance")]) await mkdir(path, { recursive: true });
  await writeFile(installer, "synthetic installer fixture");
  await writeFile(`${installer}.json`, "{}");
  await writeFile(resolve(candidate, "runtime/maintenance/yichen-updater.exe"), "synthetic helper fixture");
  const report = { status: "running", processes: [], commands: [], checks: [], counters: { original_update_attempts: 0,
    path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0, file_sha256_calls: 17, business_retries: 0 } };
  const context = { workspace, prepared: true, phase: "baseline_registered", paths, report,
    expected: { buildId: probe, baselineBuildId: baseline }, original: { person_id: "1".repeat(64), device_id: "2".repeat(32) },
    account: "synthetic-verifier-fixture", hooks: {}, check: async (_name, work) => work(), persistProgress: async () => {},
    environment: () => ({ ...process.env, YICHEN_DATA_ROOT: "private-data-override-not-recorded", PRIVATE_TEST_TOKEN: "private-env-not-recorded" }),
    native: { waitForOwnedCompletion, delay: (ms) => new Promise((done) => setTimeout(done, ms)) } };
  return context;
}

const completedFacts = (code) => {
  const lane = { readable_present: true, readable_end: true, readable_close: true, readable_error: null, bytes_observed: 0,
    writer_present: true, writer_finish: true, writer_close: true, writer_error: null };
  return { schema_version: 1, kind: "owned_child_completion", pid: 1234, child_exit: { code, signal: null }, child_close: { code, signal: null },
    spawn_error: null, child_error: null, first_failure: null, stdout: { ...lane }, stderr: { ...lane }, complete: true, timed_out: false, missing_facts: [] };
};

test("verifier reliability records real late exit and separately gated EOF independently without rewriting HOLD", async (t) => {
  const context = await reliabilityFixture(t), { root } = context.paths;
  const child = spawn(process.execPath, ["-e", "process.stdout.write('synthetic stdout'); process.stderr.write('synthetic stderr'); process.exitCode = 2;"],
    { windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  // Actual child callbacks and disk writers, with only the stdout EOF callback gated.
  const stdout = new PassThrough(); child.stdout.pipe(stdout, { end: false });
  const observedChild = { pid: child.pid, stdout, stderr: child.stderr, once: child.once.bind(child) };
  const owned = observeOwnedChild(observedChild, process.execPath, root, "late-fixture");
  owned.row.private_field = "private-owned-row-not-recorded";
  const observation = observeInstallerCompletion(context, owned, root, "late-fixture");
  context.report.status = "HOLD_failed_or_unknown_no_replay";
  context.report.failure = { code: "internal_update.observation_unknown" };
  const original = JSON.stringify(context.report);
  const receipt = resolve(root, "receipt.json"); await writeFile(receipt, original, { flag: "wx" });
  let exit;
  try {
    await observation.exitWritten;
    exit = JSON.parse(await readFile(resolve(root, "late-fixture.process-exit.json"), "utf8"));
    assert.equal(exit.facts.code, 2); assert.equal(exit.business_verdict_changed, false);
    assert.equal(owned.snapshotCompletion().complete, false, "the original EXE exit is not the later stdout EOF callback");
    assert.equal(owned.snapshotCompletion().stdout.readable_end, false);
  } finally {
    stdout.end();
    await observation.outputWritten;
  }
  const output = JSON.parse(await readFile(resolve(root, "late-fixture.output-completion.json"), "utf8"));
  assert.equal(output.facts.complete, true); assert.equal(output.facts.child_exit.code, 2);
  for (const kind of ["stdout", "stderr"]) for (const fact of ["readable_end", "readable_close", "writer_finish", "writer_close"])
    assert.equal(output.facts[kind][fact], true);
  assert.equal(await readFile(receipt, "utf8"), original); assert.equal(JSON.stringify(context.report), original);
  assert.ok(!JSON.stringify({ exit, output }).includes("private-owned-row"));
});

test("verifier reliability initializes the real normal backup root required by the exact-update publisher contract", () => {
  const workspace = resolve(import.meta.dirname, "../..");
  const expected = { ...parseArguments(argumentsFor()), installation: resolve(workspace, ".validation/fresh/installed-baseline") };
  const paths = pathsFor(workspace, expected);
  assert.equal(paths.backup, resolve(paths.root, "backup"));
  const source = prepareSession.toString();
  const initialReport = source.slice(source.indexOf("const report = {"), source.indexOf("report.input_receipts"));
  assert.match(initialReport, /backup_root:\s*paths\.backup/);
  assert.ok(!initialReport.includes("temporaryRoot"), "normal receipt must name its actual default backup path at initialization");
});

test("installed CPU verifier clears only the confirmed external runtime override in a child copy without changing the host environment", async () => {
  const hostValue = process.env.YICHEN_BEICHEN_RUNTIME_ROOT;
  const environment = { YICHEN_BEICHEN_RUNTIME_ROOT: "", yichen_beichen_runtime_root: "synthetic-external-runtime",
    YiChEn_BeIcHeN_RuNtImE_RoOt: "another-synthetic-external-runtime", PATH: "retained-path", TEMP: "I:/synthetic-temp",
    YICHEN_VERIFY_INSTALLED_CPU_SPEECH: "1", WEBVIEW2_USER_DATA_FOLDER: "I:/synthetic-profile",
    YICHEN_DATA_ROOT: "retained-until-existing-data-policy", YICHEN_BEICHEN_RUNTIME_ROOT_OTHER: "retained-unrelated-variable" };
  const original = structuredClone(environment), child = withoutExternalBeichenRuntime(environment);
  assert.notEqual(child, environment); assert.deepEqual(environment, original);
  assert.deepEqual(child, Object.fromEntries(Object.entries(original).filter(([key]) => key.toUpperCase() !== "YICHEN_BEICHEN_RUNTIME_ROOT")));
  assert.equal(process.env.YICHEN_BEICHEN_RUNTIME_ROOT, hostValue);
  const source = await readFile(new URL("./verify-internal-release-update.mjs", import.meta.url), "utf8");
  assert.ok(source.includes("withoutExternalBeichenRuntime(context.native.nativeEnvironment(context.paths.data, profile, port))"));
});

test("verifier reliability saves actual args and companion metadata before the only installer spawn without extra hashes or secrets", async (t) => {
  const context = await reliabilityFixture(t), { paths, report } = context;
  await writeFile(`${paths.installer}.cpu-data.zip`, "synthetic CPU companion");
  report.installer_declaration = { cpu_data_companion: { file_suffix: ".cpu-data.zip", length: 23, sha256: sha } };
  context.installerEligibility = { status: "passed", candidate_build_id: probe };
  let exit, completion, starts = 0;
  const owned = { row: { pid: 1234, executable: paths.installer, private: "private-owned-metadata" },
    exit: new Promise((done) => { exit = done; }), completion: new Promise((done) => { completion = done; }) };
  context.native.startOwned = (executable, args, options, evidence, label) => {
    starts++; assert.equal(executable, paths.installer); assert.equal(evidence, paths.root);
    assert.equal(options.env.YICHEN_DATA_ROOT, undefined);
    const metadata = JSON.parse(readFileSync(resolve(evidence, `${label}.launch.json`), "utf8"));
    assert.deepEqual(metadata.args, args); assert.equal(metadata.recorded_before_spawn, true);
    assert.deepEqual(args, ["/S", "/UPDATE", `/TARGET=${paths.installation}`, `/BACKUP=${paths.backup}`,
      `/RECEIPT=${paths.receipt}`, `/RESULT=${paths.result}`, "/CONFIRMUPDATE"]);
    assert.equal(metadata.files.length, 3); assert.equal(report.counters.original_update_attempts, 1);
    assert.equal(metadata.files[2].length, Buffer.byteLength("synthetic CPU companion"));
    assert.ok(!JSON.stringify(metadata).includes("private-"));
    return owned;
  };
  await startObservedUpdateInstaller(context, "actual-fixture");
  await assert.rejects(startObservedUpdateInstaller(context, "another-attempt"), /already_attempted_no_replay/);
  assert.equal(starts, 1); assert.equal(report.counters.file_sha256_calls, 17);
  owned.row.exit = { code: 2, signal: null }; exit(owned.row.exit); completion(completedFacts(2));
  await Promise.all(context.installerObservations.flatMap((observation) => [observation.exitWritten, observation.outputWritten]));
});

function helperFixture(context, ready, order = []) {
  let starts = 0;
  context.native.startOwned = (executable, args, options, evidence, label) => {
    starts++; order.push("candidate-helper-preview");
    assert.equal(executable, resolve(context.paths.candidate, "runtime/maintenance/yichen-updater.exe"));
    assert.equal(args[0], "installer-preview"); assert.ok(!args.includes("installer-update") && !args.includes("--result"));
    assert.equal(options.env.YICHEN_DATA_ROOT, undefined);
    const field = (name) => args[args.indexOf(name) + 1];
    assert.equal(field("--backup-root"), evidence); assert.notEqual(evidence, context.paths.backup);
    const plan = { schema_version: 1, ready: true, scope: "whole_release_program_only", installation_layout: "flat_default_data", activation: null,
      installation_root: context.paths.installation, resource_root: context.paths.installation, data_root: context.paths.data,
      backup_root: evidence, candidate_root: context.paths.candidate, current_build_id: baseline, candidate_build_id: probe };
    const result = ready ? plan : { schema_version: 1, outcome: "rejected", error_code: "maintenance.package_support_declaration_invalid",
      error: "private-unretained-error-detail" };
    writeFileSync(resolve(evidence, `${label}.stdout.log`), JSON.stringify(result));
    writeFileSync(resolve(evidence, `${label}.stderr.log`), "");
    if (ready) { writeFileSync(field("--receipt"), JSON.stringify(plan)); writeFileSync(field("--ui-output"), "[preview]\nready=true\n"); }
    const row = { pid: 1234, executable, exit: { code: ready ? 0 : 2, signal: null } };
    return { row, exit: Promise.resolve(row.exit), completion: Promise.resolve(completedFacts(row.exit.code)), snapshotCompletion: () => completedFacts(row.exit.code) };
  };
  return () => starts;
}

test("verifier reliability rejects candidate helper qualification before seed or real EXE and never turns it into an actual preview", async (t) => {
  const context = await reliabilityFixture(t), starts = helperFixture(context, false);
  let seeds = 0;
  context.hooks.beforeUpgrade = async () => { seeds++; assert.fail("business seed must not start"); };
  await assert.rejects(seedOwners(context), /candidate_helper_preflight_rejected/);
  assert.equal(seeds, 0); assert.equal(starts(), 1); assert.equal(context.report.counters.original_update_attempts, 0);
  assert.equal(context.report.counters.file_sha256_calls, 17); assert.equal(context.update, undefined);
  const record = JSON.parse(await readFile(resolve(context.paths.root, "candidate-helper-preflight/qualification.json"), "utf8"));
  assert.equal(record.status, "HOLD_rejected_or_unknown_no_replay");
  assert.equal(record.helper_result.error_code, "maintenance.package_support_declaration_invalid");
  assert.equal(record.actual_exe_preview_performed, false); assert.equal(record.actual_backup_absent, true);
  assert.equal(record.maintenance_controls_unchanged, true); assert.equal(record.diagnostic_outputs_only, true);
  assert.ok(!JSON.stringify(record).includes("private-"));
  await assert.rejects(seedOwners(context), /candidate_helper_eligibility_required/);
  await assert.rejects(preflightInstallerEligibility(context), /already_attempted_no_replay/);
  assert.equal(starts(), 1); assert.equal(seeds, 0);
});

test("verifier reliability keeps successful helper qualification separate from NSIS preview and seeds only afterwards", async (t) => {
  const context = await reliabilityFixture(t), order = [], starts = helperFixture(context, true, order);
  context.hooks.beforeUpgrade = async () => {
    order.push("business-seed");
    assert.equal(context.installerEligibility.status, "passed");
    return { kind: "internal_release_owner_readback", schema_version: 1, phase: "before_upgrade", status: "passed", auth_mode: "normal", same_data_root_required: true };
  };
  await seedOwners(context);
  assert.deepEqual(order, ["candidate-helper-preview", "business-seed"]); assert.equal(starts(), 1);
  assert.equal(context.phase, "owners_seeded"); assert.equal(context.plan, undefined); assert.equal(context.report.preview, undefined);
  assert.equal(context.installerEligibility.actual_backup_absent, true); assert.equal(context.report.counters.original_update_attempts, 0);
});

test("verifier reliability observes 45-minute preparation and commit limits but rejects an early original exit immediately", async (t) => {
  assert.equal(INSTALLER_OBSERVATION_BUDGETS.preparation_ms, 2_700_000);
  assert.equal(INSTALLER_OBSERVATION_BUDGETS.post_cold_commit_ms, 2_700_000);
  assert.equal(INSTALLER_OBSERVATION_BUDGETS.measured_fresh_preparation_ms, 1_474_000);
  for (const evidenceFirst of [false, true]) {
    let ended, entered, probes = 0, clock = 0;
    const ready = new Promise((done) => { entered = done; });
    const owned = { row: {}, exit: new Promise((done) => { ended = done; }) };
    const context = { update: owned };
    const waiting = waitForInstallerStage(context, async () => { probes++; return false; }, {
      timeoutMs: 2_700_000, earlyExitCode: "internal_update.synthetic_early_exit", evidenceFirst,
      now: () => clock, pause: () => { entered(); return new Promise(() => {}); } });
    await ready; owned.row.exit = { code: 0, signal: null }; ended(owned.row.exit);
    await assert.rejects(waiting, /synthetic_early_exit/);
    assert.equal(clock, 0); assert.ok(probes <= 2);
  }
  let clock = 0, pauses = 0;
  await assert.rejects(waitForInstallerStage({ update: { row: {}, exit: new Promise(() => {}) } }, async () => false, {
    timeoutMs: 2_700_000, earlyExitCode: "internal_update.synthetic_early_exit", now: () => clock,
    pause: async (milliseconds) => { assert.equal(milliseconds, 1500); pauses++; clock = 2_700_000; } }), /observation_unknown/);
  assert.equal(pauses, 1);
  const context = await reliabilityFixture(t);
  context.phase = "baseline_closed_waiting_commit";
  context.update = { row: { exit: { code: 0, signal: null } }, exit: Promise.resolve({ code: 0, signal: null }) };
  await assert.rejects(observeCommit(context), /installer_ended_before_result/);
  await assert.rejects(observeCommit(context), /phase_already_attempted_no_replay/);
});

test("verifier reliability releases only owned provider and CDP resources after actual-update HOLD without App control or replay", async () => {
  const originalFailure = { code: "internal_update.cold_wait_not_proven" }, actions = [];
  let connected = true;
  const peer = { browser: { isConnected: () => connected, close: async () => { actions.push("owned-cdp-close"); connected = false; } } };
  const context = { report: { status: "HOLD_failed_or_unknown_no_replay", failure: originalFailure, counters: { original_update_attempts: 1 } },
    peer, update: { row: {} }, verifierCdpPeers: new Set([peer]), ownerHookContext: { ownerState: {} },
    native: { normalExit: () => assert.fail("must not exit the App after update start"), startOwned: () => assert.fail("must not replay installer") },
    call: () => assert.fail("must not issue product commands"),
    hooks: { closeOwnedVerificationResources: async () => { actions.push("owned-provider-close"); return { status: "closed" }; } } };
  const cleanup = await closeVerifierResourcesAfterFailure(context);
  assert.equal(cleanup.status, "completed"); assert.deepEqual(actions, ["owned-provider-close", "owned-cdp-close"]);
  assert.equal(cleanup.product_lifecycle_actions, 0); assert.equal(cleanup.replayed_business_actions, false);
  assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay"); assert.deepEqual(context.report.failure, originalFailure);
  await closeVerifierResourcesAfterFailure(context); assert.equal(actions.length, 2);
  assert.match(cleanup.installer_observation, /not_business_progress/);
  const source = execute.toString();
  assert.ok(source.indexOf("await closeVerifierResourcesAfterFailure(context)") < source.indexOf("await finalizeSession(context)"));
  assert.ok(!source.includes("await context.update.exit"));
});

test("late commit observer retains original ownership and first HOLD within a finite three-hour total", async t => {
  const context = await reliabilityFixture(t);
  context.phase = "original_commit_observation_started";
  context.passphrase = "synthetic-unwritten-passphrase";
  const pending = new Promise(() => {});
  context.update = { row: { executable: context.paths.installer, pid: 1234 },
    child: { pid: 1234, exitCode: null, signalCode: null, killed: false },
    exit: pending, completion: pending, snapshotCompletion: () => ({ first_failure: null }) };
  context.report.processes.push(context.update.row);
  context.report.counters.original_update_attempts = 1;
  const original = Object.assign(new Error("synthetic timeout"), { gateCode: "internal_update.observation_unknown" });
  let waits = 0;
  await continueOriginalCommitObservation(context, original, { waitForStage: async (same, ready, options) => {
    waits++;
    assert.equal(same, context);
    assert.equal(options.timeoutMs, 135 * 60_000);
    assert.equal(options.evidenceFirst, true);
    assert.equal(typeof ready, "function");
  } });
  assert.equal(waits, 1);
  assert.equal(context.report.counters.original_update_attempts, 1);
  assert.equal(context.report.late_original_commit_observation.total_post_cold_observer_bound_ms, 180 * 60_000);
  const first = await readFile(context.report.first_commit_observation_hold.path, "utf8");
  assert.equal(JSON.parse(first).status, "HOLD_failed_or_unknown_no_replay");
  assert.ok(!first.includes(context.passphrase));
  await assert.rejects(continueOriginalCommitObservation(context, original), /original_late_observation_not_owned_or_live/);
  assert.equal(await readFile(context.report.first_commit_observation_hold.path, "utf8"), first);
});

test("late commit polling remains bounded and accepts the original result after the former deadline", async () => {
  const context = { update: { row: {}, exit: new Promise(() => {}) } };
  let clock = 0;
  await waitForInstallerStage(context, async () => clock > 60 * 60_000, {
    timeoutMs: INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms, evidenceFirst: true,
    now: () => clock, pause: async () => { clock = 70 * 60_000; },
  });
  await assert.rejects(waitForInstallerStage(context, async () => false, {
    timeoutMs: INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms + 1,
  }), /installer_observation_bound_invalid/);
  clock = 0;
  await assert.rejects(waitForInstallerStage(context, async () => false, {
    timeoutMs: INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms, now: () => clock,
    pause: async () => { clock = INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms; },
  }), /observation_unknown/);
});

test("verifier reliability retains refusal or unknown self-resource cleanup evidence without a fallback action or sensitive error", async () => {
  for (const mode of ["unknown-peer", "provider-refused", "provider-unknown", "cdp-unknown"]) {
    let closes = 0;
    const peer = { browser: { isConnected: () => true, close: async () => { closes++; throw new Error("private-cdp-token"); } } };
    const context = { report: { status: "HOLD_failed_or_unknown_no_replay", failure: { code: "internal_update.observation_unknown" } },
      peer, update: {}, verifierCdpPeers: new Set(mode === "unknown-peer" ? [] : [peer]), ownerHookContext: { ownerState: {} },
      hooks: { closeOwnedVerificationResources: async () => {
        if (mode === "provider-unknown") throw new Error("private-provider-token");
        return { status: mode === "provider-refused" ? "refused_or_unknown" : "closed" };
      } } };
    const cleanup = await closeVerifierResourcesAfterFailure(context);
    assert.equal(cleanup.status, "HOLD_cleanup_failed_or_unknown_no_replay");
    assert.equal(closes, mode === "unknown-peer" ? 0 : 1);
    assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay");
    assert.equal(context.report.failure.code, "internal_update.observation_unknown");
    assert.ok(!JSON.stringify(cleanup).includes("private-"));
    await closeVerifierResourcesAfterFailure(context); assert.equal(closes, mode === "unknown-peer" ? 0 : 1);
  }
});

function diagnosticIni({ pid = 31415, code = 0, mode = "update", invalidToken = false, incomplete = false, emptyDefault = false } = {}) {
  const text = (emptyDefault ? "[DEFAULT]\r\n" : "") + `[diagnostic]\r\nschema_version=1\r\npid=${pid}\r\nevidence_role=observation_only\r\n`
    + "[event_1]\r\nstage=options\r\nstatus=started\r\nmode=fresh\r\nhelper_exit=\r\nerror_code=\r\ncode_source=none\r\n"
    + `[event_2]\r\nstage=preview\r\nstatus=${code === 0 ? "passed" : "failed"}\r\nmode=${mode}\r\nhelper_exit=${code}\r\n`
    + `error_code=${invalidToken ? "private helper detail must not be copied" : code === 0 ? "" : "maintenance.package_support_declaration_invalid"}\r\ncode_source=${code === 0 ? "none" : "helper"}\r\n`
    + (incomplete ? "" : `[final]\r\nbusiness_exit=${code}\r\nevent_count=2\r\ncomplete=true\r\n`);
  return Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(text, "utf16le")]);
}

async function nsisDiagnosticFixture(t, { supported = true, evidenceName = "update diagnostic evidence" } = {}) {
  const context = await reliabilityFixture(t, { evidenceName });
  context.installerEligibility = { status: "passed", candidate_build_id: probe };
  context.report.installer_declaration = supported ? { installer_diagnostic_schema_version: 1 } : {};
  const state = { starts: 0, appExits: 0, args: null };
  let exit, completion;
  const owned = { row: { pid: 31415, executable: context.paths.installer },
    exit: new Promise((done) => { exit = done; }), completion: new Promise((done) => { completion = done; }),
    snapshotCompletion: () => completedFacts(owned.row.exit?.code ?? 0) };
  context.native.startOwned = (executable, args, options, evidence, label) => {
    state.starts++; state.args = args;
    assert.equal(executable, context.paths.installer); assert.equal(evidence, context.paths.root);
    state.launch = JSON.parse(readFileSync(resolve(evidence, `${label}.launch.json`), "utf8"));
    assert.deepEqual(state.launch.args, args);
    return owned;
  };
  context.native.normalExit = async () => {
    state.appExits++;
    context.report.natural_exit = { code: 0, signal: null };
    context.report.exit_acknowledgement = { kind: "acknowledged", accepted: true };
  };
  const finish = async ({ code = 0, log = diagnosticIni({ code }), missing = false, signal = null } = {}) => {
    if (context.installerDiagnostic && !missing) await writeFile(context.installerDiagnostic.path, log, { flag: "wx" });
    owned.row.exit = { code, signal }; exit(owned.row.exit); completion(completedFacts(code));
    return context.installerDiagnostic?.observation;
  };
  const closeNormal = async () => {
    context.phase = "probe_login_and_readback_attempted";
    context.peer = { record: context.report };
    context.report.updated_process = { pid: 23456, executable: resolve(context.paths.installation, "releases", probe, "yichen.exe") };
    context.report.commit = { outcome: "committed" };
    return closeReadbackProbe(context);
  };
  return { context, state, owned, finish, closeNormal };
}

test("NSIS diagnostic capability requires integer one; missing legacy capability preserves original update args", async (t) => {
  const fixture = await nsisDiagnosticFixture(t, { supported: false }), { context } = fixture;
  const receipt = { schema_version: 2, status: "compiled_not_runtime_accepted", package_profile: "internal", release_channel: "internal",
    release_role: "upgrade_probe", fresh_only: false, build_id: probe, source_root: context.paths.candidate, output: context.paths.installer,
    sha256: sha, length: 123, update_existing_flat_default_installation: true, update_unmapped_external_data: false,
    update_existing_managed_installation: true, update_data_root_input: false, update_os_privilege_elevation: false,
    update_automatic_process_termination: false, automatic_application_start: { update_after_commit: true } };
  const expected = { ...context.expected, installerSha256: sha };
  assert.doesNotThrow(() => validateInstallerReceipt(receipt, context.paths, expected, 123));
  assert.doesNotThrow(() => validateInstallerReceipt({ ...receipt, installer_diagnostic_schema_version: 1 }, context.paths, expected, 123));
  for (const value of [true, "1", 0, 2, 1.5, null])
    assert.throws(() => validateInstallerReceipt({ ...receipt, installer_diagnostic_schema_version: value }, context.paths, expected, 123), /diagnostic_capability_invalid/);
  await startObservedUpdateInstaller(context, "legacy-update");
  assert.deepEqual(fixture.state.args, ["/S", "/UPDATE", `/TARGET=${context.paths.installation}`, `/BACKUP=${context.paths.backup}`,
    `/RECEIPT=${context.paths.receipt}`, `/RESULT=${context.paths.result}`, "/CONFIRMUPDATE"]);
  assert.equal(context.report.installer_diagnostics.status, "legacy_unsupported");
  assert.equal(context.installerDiagnostic, undefined); assert.equal(context.installerObservations[0].diagnosticWritten, undefined);
  await fixture.finish();
  await Promise.all(context.installerObservations.flatMap((observation) => [observation.exitWritten, observation.outputWritten]));
});

test("NSIS diagnostic supported update saves the exact new scoped argument and validates the real parser before success", async (t) => {
  const fixture = await nsisDiagnosticFixture(t), { context } = fixture;
  await startObservedUpdateInstaller(context, "diagnostic-update");
  assert.equal(fixture.state.args.at(-1), `/DIAGNOSTIC=${resolve(context.paths.root, "diagnostic-update.installer-diagnostic.ini")}`);
  assert.ok(context.paths.root.includes(" ")); assert.equal(fixture.state.args.filter((arg) => arg.startsWith("/DIAGNOSTIC=")).length, 1);
  assert.deepEqual(fixture.state.launch.args, fixture.state.args); assert.equal(fixture.state.launch.recorded_before_spawn, true);
  const observation = await fixture.finish();
  assert.equal(observation.status, "observed"); assert.equal(observation.diagnostic.pid, 31415);
  assert.equal(observation.diagnostic.business_exit, 0); assert.equal(observation.diagnostic.complete, true);
  assert.deepEqual(observation.diagnostic.events.map((event) => event.mode), ["fresh", "update"]);
  await fixture.closeNormal();
  assert.equal(context.report.status, "passed"); assert.equal(context.report.installer_diagnostics.status, "observed");
  assert.equal(fixture.state.starts, 1); assert.equal(fixture.state.appExits, 1);
  assert.equal(context.report.counters.original_update_attempts, 1);
});

test("NSIS diagnostic refuses existing destinations or invalid caller capability before a child can start", async (t) => {
  for (const suffix of ["installer-diagnostic.ini", "installer-diagnostic-observation.json"]) {
    const fixture = await nsisDiagnosticFixture(t), path = resolve(fixture.context.paths.root, `blocked-update.${suffix}`);
    await writeFile(path, "preexisting evidence must remain", { flag: "wx" });
    await assert.rejects(startObservedUpdateInstaller(fixture.context, "blocked-update"), /diagnostic_destination_not_new/);
    assert.equal(fixture.state.starts, 0); assert.equal(fixture.context.report.counters.original_update_attempts, 0);
    assert.equal(await readFile(path, "utf8"), "preexisting evidence must remain");
  }
  const fixture = await nsisDiagnosticFixture(t);
  fixture.context.report.installer_declaration.installer_diagnostic_schema_version = true;
  await assert.rejects(startObservedUpdateInstaller(fixture.context, "invalid-capability"), /diagnostic_capability_invalid/);
  assert.equal(fixture.state.starts, 0); assert.equal(fixture.context.report.counters.original_update_attempts, 0);
});

test("NSIS diagnostic capability never adds the switch to the candidate helper preview", async (t) => {
  const context = await reliabilityFixture(t);
  context.report.installer_declaration = { installer_diagnostic_schema_version: 1 };
  helperFixture(context, true);
  const start = context.native.startOwned;
  context.native.startOwned = (executable, args, ...rest) => {
    assert.ok(!args.some((arg) => arg.startsWith("/DIAGNOSTIC=")));
    return start(executable, args, ...rest);
  };
  await preflightInstallerEligibility(context);
  assert.equal(context.installerDiagnostic, undefined); assert.equal(context.report.installer_diagnostics, undefined);
  assert.equal(context.report.counters.original_update_attempts, 0);
});

test("NSIS diagnostic real parser rejects wrong PID, exit, final mode, incomplete or unsafe logs without changing business facts", async (t) => {
  for (const options of [{ pid: 31416 }, { code: 2 }, { mode: "fresh" }, { incomplete: true }, { invalidToken: true }, { missing: true }, { emptyDefault: true }]) {
    const fixture = await nsisDiagnosticFixture(t), { context } = fixture;
    await startObservedUpdateInstaller(context, "invalid-diagnostic");
    const observation = await fixture.finish({ code: 0, log: diagnosticIni(options), missing: options.missing === true });
    assert.equal(observation.status, "unproved"); assert.equal(observation.code, "internal_update.installer_diagnostic_unproved");
    const artifact = JSON.parse(await readFile(context.report.installer_diagnostics.observation_artifact, "utf8"));
    assert.equal(artifact.facts.status, "unproved"); assert.equal(artifact.facts.natural_exit.code, 0);
    assert.ok(!JSON.stringify(artifact).includes("private helper detail"));
    await assert.rejects(fixture.closeNormal(), /installer_diagnostic_unproved/);
    assert.equal(context.update.row.exit.code, 0); assert.equal(context.report.commit.outcome, "committed");
    assert.notEqual(context.report.status, "passed"); assert.equal(context.report.counters.original_update_attempts, 1);
    await assert.rejects(startObservedUpdateInstaller(context, "no-replay"), /already_attempted_no_replay/);
    assert.equal(fixture.state.starts, 1);
  }
});

test("NSIS diagnostic late failed-business observation is create-only side evidence and never rewrites HOLD or counters", async (t) => {
  const fixture = await nsisDiagnosticFixture(t), { context } = fixture;
  await startObservedUpdateInstaller(context, "late-diagnostic");
  context.report.status = "HOLD_failed_or_unknown_no_replay";
  context.report.failure = { code: "internal_update.installer_ended_before_cold_wait" };
  const original = JSON.stringify(context.report), counters = structuredClone(context.report.counters);
  const receipt = resolve(context.paths.root, "receipt.json"); await writeFile(receipt, original, { flag: "wx" });
  const observation = await fixture.finish({ code: 2 });
  assert.equal(observation.status, "observed"); assert.equal(observation.diagnostic.business_exit, 2);
  assert.equal(observation.diagnostic.events.at(-1).error_code, "maintenance.package_support_declaration_invalid");
  assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay");
  assert.equal(context.report.failure.code, "internal_update.installer_ended_before_cold_wait");
  assert.equal(context.report.installer_diagnostics.status, "requested"); assert.deepEqual(context.report.counters, counters);
  assert.equal(await readFile(receipt, "utf8"), original);
  const before = await readFile(context.report.installer_diagnostics.observation_artifact, "utf8");
  assert.equal(JSON.parse(before).facts.business_verdict_changed, false);
  await assert.rejects(startObservedUpdateInstaller(context, "no-replay"), /already_attempted_no_replay/);
  assert.equal(await readFile(context.report.installer_diagnostics.observation_artifact, "utf8"), before);
  assert.equal(fixture.state.starts, 1); assert.equal(fixture.state.appExits, 0);
});

test("NSIS diagnostic unknown original startup preserves planned args and consumes the attempt without a replay", async (t) => {
  const fixture = await nsisDiagnosticFixture(t), { context } = fixture;
  context.native.startOwned = () => { fixture.state.starts++; throw new Error("synthetic startup is unobserved"); };
  await assert.rejects(startObservedUpdateInstaller(context, "unknown-start"), /startup is unobserved/);
  assert.equal(context.report.counters.original_update_attempts, 1); assert.equal(context.update, undefined);
  assert.equal(context.installerDiagnostic.observation, undefined);
  const metadata = JSON.parse(await readFile(resolve(context.paths.root, "unknown-start.launch.json"), "utf8"));
  assert.equal(metadata.args.at(-1), `/DIAGNOSTIC=${context.installerDiagnostic.path}`);
  await assert.rejects(startObservedUpdateInstaller(context, "no-replay"), /already_attempted_no_replay/);
  assert.equal(fixture.state.starts, 1); assert.equal(fixture.state.appExits, 0);
});

async function originalResultFixture(t, { exited = false, outcome = "blocked", phase = "blocked", errorCode = "maintenance.custom_data_not_preserved" } = {}) {
  const context = await reliabilityFixture(t);
  const session = "f".repeat(64), journalPath = resolve(context.paths.backup, `yichen-upgrade-${session}`, "maintenance-journal.json");
  await mkdir(context.paths.backup);
  context.phase = "original_commit_observation_started";
  context.locator = { schema_version: 1, outcome: "uncertain", phase: null, session_id: session, journal_path: journalPath,
    current_build_id: baseline, candidate_build_id: probe };
  context.journalPath = journalPath;
  context.plan = { candidate_root: context.paths.candidate };
  context.update = { row: exited ? { exit: { code: 2, signal: null } } : {} };
  context.persistProgress = () => assert.fail("a noncommitted result cannot persist a successful phase");
  context.call = () => assert.fail("result readback must not issue business/native actions");
  context.check = async (name, action) => {
    const row = { name, status: "unknown" }; context.report.checks.push(row);
    try { const value = await action(); row.status = "passed"; return value; }
    catch (error) { row.failure = safeFailure(error); throw error; }
  };
  const result = { schema_version: 1, outcome, phase, session_id: session, journal_path: journalPath,
    current_build_id: baseline, candidate_build_id: probe, active_build_id: null, error_code: errorCode,
    error: "private free-form error and journal path must not be copied", application_started: false, authenticated_owner_readback_performed: false };
  return { context, result, write: () => writeFile(context.paths.result, JSON.stringify(result), { flag: "wx" }) };
}

test("short-slot readback proves the installed full manifest, backup and pending state before reporting commit", async (t) => {
  for (const failure of [null, "same-prefix", "pending"]) {
    const context = await reliabilityFixture(t);
    const f = shortCommitFixture(context.paths);
    const resource = releaseSlot(f.paths.installation, f.expected.buildId, 2);
    const session = dirname(f.locator.journal_path), sentinel = "Synthetic Internal next-update preservation probe.\n";
    const selectedManifest = JSON.stringify({ build_id: failure === "same-prefix" ? probe.slice(0, 16) + "a".repeat(48) : probe,
      activation: { startup_protocol: 2 } });
    f.expected.manifestSha256 = digest(selectedManifest);
    for (const path of [resource, resolve(session, "old-program"), resolve(session, "old-data/internal-update-empty"),
      resolve(f.paths.data, "internal-update-empty"), resolve(f.paths.data, "system")]) await mkdir(path, { recursive: true });
    const inventory = JSON.stringify({ program: [], program_directories: [], data_directories: ["internal-update-empty"],
      data: [{ path: "internal-update-preservation.txt", sha256: digest(sentinel), size_bytes: Buffer.byteLength(sentinel) }] });
    f.journal.inventory_sha256 = digest(inventory);
    for (const [path, bytes] of [
      [f.locator.journal_path, JSON.stringify(f.journal)], [f.paths.result, JSON.stringify(f.completion)],
      [resolve(f.paths.installation, "active-release.json"), JSON.stringify(f.candidate)],
      [resolve(resource, "yichen-release-manifest.json"), selectedManifest], [resolve(session, "backup-inventory.json"), inventory],
      [resolve(session, "old-data/internal-update-preservation.txt"), sentinel], [resolve(f.paths.data, "internal-update-preservation.txt"), sentinel],
    ]) await writeFile(path, bytes);
    if (failure === "pending") await writeFile(resolve(f.paths.data, "system/maintenance-pending.json"), "not cleared");
    context.report.persistent_catalog = { transition_scope: "same_contract" };
    context.report.counters.byte_sha256_calls = 0;
    Object.assign(context, { expected: f.expected, phase: "original_commit_observation_started", plan: f.plan,
      locator: f.locator, journalPath: f.locator.journal_path, update: { row: {} } });
    context.call = () => assert.fail("disk readback does not issue native or business calls");
    if (failure) {
      await assert.rejects(readCommittedResult(context), failure === "pending" ? /pending_not_cleared/ : /short_selected_manifest_mismatch/);
      assert.equal(context.report.commit, undefined);
      assert.equal(context.report.short_slot_proof, undefined);
    } else {
      assert.equal((await readCommittedResult(context)).active_build_id, probe);
      assert.deepEqual(context.report.short_slot_proof, { startup_protocol: 2, resource_root: resource,
        selected_manifest_sha256: f.expected.manifestSha256, root_handoff: false });
      assert.equal(context.phase, "committed");
      assert.equal(context.report.transaction_proof.authenticated_owner_validation, false);
    }
  }
});

test("original installer result preserves the bound blocked business error before commit-only files for either exit ordering", async (t) => {
  for (const exited of [false, true]) {
    const fixture = await originalResultFixture(t, { exited }), { context } = fixture;
    await fixture.write();
    context.report.status = "HOLD_failed_or_unknown_no_replay";
    context.report.failure = { code: "internal_update.unclassified_failure" };
    const original = JSON.stringify(context.report), receipt = resolve(context.paths.root, "receipt.json");
    await writeFile(receipt, original, { flag: "wx" });
    let observed;
    await assert.rejects(readCommittedResult(context), (error) => { observed = safeFailure(error); return true; });
    assert.deepEqual(observed, { code: "internal_update.installer_not_plain_committed", source: "original_installer_result_file",
      installer_outcome: "blocked", installer_phase: "blocked", installer_error_code: "maintenance.custom_data_not_preserved" });
    assert.equal(context.report.checks[0].status, "unknown"); assert.deepEqual(context.report.checks[0].failure, observed);
    assert.equal(context.report.counters.json_reads, 1, "no journal or missing active-release descriptor is read for a blocked result");
    assert.equal(context.report.installer_noncommitted_result.reported_only, true);
    assert.equal(context.report.installer_noncommitted_result.accepted_as_committed, false);
    assert.equal(context.report.commit, undefined); assert.equal(context.report.transaction_proof, undefined);
    assert.equal(context.report.status, "HOLD_failed_or_unknown_no_replay");
    assert.equal(context.report.failure.code, "internal_update.unclassified_failure");
    assert.equal(await readFile(receipt, "utf8"), original);
    assert.ok(!JSON.stringify(context.report).includes("private free-form"));
    await assert.rejects(readCommittedResult(context), /phase_already_attempted_no_replay/);
  }
});

test("original installer result rejects foreign or malformed bindings instead of promoting their business error", async (t) => {
  for (const mutate of [
    (result) => { result.schema_version = 2; }, (result) => { result.outcome = "future_outcome"; },
    (result) => { result.session_id = "e".repeat(64); }, (result) => { result.current_build_id = "d".repeat(64); },
    (result) => { result.candidate_build_id = "d".repeat(64); }, (result) => { result.journal_path = resolve(".validation/foreign/journal.json"); },
    (result) => { result.phase = "blocked; private detail"; },
  ]) {
    const fixture = await originalResultFixture(t); mutate(fixture.result); await fixture.write();
    await assert.rejects(readCommittedResult(fixture.context), (error) => {
      assert.deepEqual(safeFailure(error), { code: "internal_update.installer_result_binding_invalid" }); return true;
    });
    assert.equal(fixture.context.report.installer_noncommitted_result, undefined);
    assert.equal(fixture.context.report.checks[0].status, "unknown");
    assert.ok(!JSON.stringify(fixture.context.report).includes("private detail"));
  }
});

test("original installer result leaves uncertain outcomes unknown and withholds free text or malformed error codes", async (t) => {
  for (const errorCode of ["installer.activation_result_uncertain", "maintenance.error; private secret", ["maintenance.custom_data_not_preserved"]]) {
    const fixture = await originalResultFixture(t, { outcome: "uncertain", phase: null, errorCode });
    await fixture.write();
    await assert.rejects(readCommittedResult(fixture.context), (error) => {
      const failure = safeFailure(error);
      assert.equal(failure.installer_outcome, "uncertain"); assert.equal(failure.installer_phase, null);
      assert.equal(failure.installer_error_code, typeof errorCode === "string" && !errorCode.includes(";") ? errorCode : null);
      assert.ok(!JSON.stringify(failure).includes("private")); return true;
    });
    assert.equal(fixture.context.report.checks[0].status, "unknown");
    assert.equal(fixture.context.report.installer_noncommitted_result.reported_only, true);
    assert.equal(fixture.context.report.commit, undefined); assert.equal(fixture.context.report.transaction_proof, undefined);
    assert.ok(!JSON.stringify(fixture.context.report).includes("private"));
  }
});

test("original installer result still requires commit artifacts and never substitutes an independent diagnostic for the business result", async (t) => {
  const committed = await originalResultFixture(t, { outcome: "committed", phase: "activated_without_data_migration", errorCode: null });
  await committed.write();
  await mkdir(dirname(committed.context.journalPath));
  await writeFile(committed.context.journalPath, "{}");
  await assert.rejects(readCommittedResult(committed.context), (error) => error.code === "ENOENT");
  assert.equal(committed.context.report.installer_noncommitted_result, undefined);
  assert.equal(committed.context.report.commit, undefined); assert.equal(committed.context.report.checks[0].status, "unknown");
  const diagnosticOnly = await originalResultFixture(t);
  diagnosticOnly.context.report.installer_diagnostics = { supported: true, status: "observed",
    observation: { diagnostic: { business_exit: 2, error_code: "maintenance.custom_data_not_preserved" } } };
  await assert.rejects(readCommittedResult(diagnosticOnly.context), (error) => {
    assert.equal(error.code, "ENOENT"); assert.equal(safeFailure(error).installer_error_code, undefined); return true;
  });
  assert.equal(diagnosticOnly.context.report.installer_noncommitted_result, undefined);
  assert.equal(diagnosticOnly.context.report.commit, undefined);
});
