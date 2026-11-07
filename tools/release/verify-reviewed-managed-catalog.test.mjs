import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { gunzipSync } from "node:zlib";
import test from "node:test";
import { classifyOwnerCatalogTransition, isReviewedT13SourceCatalog, reviewedManagedLegacyProjection,
  REVIEWED_MANAGED_CATALOG_SCOPE, REVIEWED_MANAGED_PROGRAM_SCOPE, validateManifest,
  validateProgramOnlyValidation, validPersistentOwnerCatalog } from "./verify-internal-release-update.mjs";

const bytes = gunzipSync(await readFile(new URL("../../apps/yichen-maintenance/tests/fixtures/t13-20261105/yichen-release-manifest.json.gz", import.meta.url)));
const previous = JSON.parse(bytes);
const source = previous.maintenance.persistent_owner_catalog;
const a08 = JSON.parse(gunzipSync(await readFile(new URL("../../apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz", import.meta.url))));
const target = JSON.parse(await readFile(new URL("../../architecture/persistent_owner_catalog.json", import.meta.url)));
const identity = { sourceBuildId: "598be239b78ad456a456b3f5b8c33d2dc0e08f4f5f63ab85f7cee05ff7ba015d",
  sourceManifestSha256: "edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e" };

test("managed declaration source validation binds exact t13 bytes without admitting its old catalog as current", () => {
  assert.equal(createHash("sha256").update(bytes).digest("hex"), identity.sourceManifestSha256);
  assert.equal(previous.build_id, identity.sourceBuildId);
  assert.equal(isReviewedT13SourceCatalog(source), true);
  assert.equal(validPersistentOwnerCatalog(source), false);
  assert.equal(validPersistentOwnerCatalog(target), true);
  assert.ok(validateManifest(previous, identity.sourceBuildId, null, { verifiedManifestSha256: identity.sourceManifestSha256 }).size > 2);
  for (const hash of [null, "e".repeat(64)])
    assert.throws(() => validateManifest(previous, identity.sourceBuildId, null, { verifiedManifestSha256: hash }), /maintenance_contract_invalid/);
  const untrusted = { ...previous, maintenance: { ...previous.maintenance, persistent_owner_catalog: structuredClone(source) } };
  untrusted.maintenance.persistent_owner_catalog.source_bindings[0].sha256 = "d".repeat(64);
  assert.throws(() => validateManifest(untrusted, identity.sourceBuildId, null, { verifiedManifestSha256: identity.sourceManifestSha256 }), /maintenance_contract_invalid/);
});

test("managed declaration projection and classifier retain exact source-kind and target pins", () => {
  assert.deepEqual(reviewedManagedLegacyProjection(target), source);
  assert.equal(classifyOwnerCatalogTransition(source, target, identity), REVIEWED_MANAGED_CATALOG_SCOPE);
  for (const key of ["sourceBuildId", "sourceManifestSha256"])
    assert.throws(() => classifyOwnerCatalogTransition(source, target, { ...identity, [key]: "f".repeat(64) }), /transition_not_admitted/);
  const a08Identity = { sourceBuildId: "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
    sourceManifestSha256: "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea" };
  assert.equal(classifyOwnerCatalogTransition(a08.maintenance.persistent_owner_catalog, target, a08Identity), REVIEWED_MANAGED_CATALOG_SCOPE);
  assert.throws(() => classifyOwnerCatalogTransition(source, target, a08Identity), /transition_not_admitted/);
  assert.throws(() => classifyOwnerCatalogTransition(a08.maintenance.persistent_owner_catalog, target, identity), /transition_not_admitted/);
});

test("managed declaration classifier rejects any undeclared root owner leaf pending or source change", () => {
  const maintenance = (catalog) => catalog.owners.find((owner) => owner.owner === "yichen.maintenance");
  for (const change of [
    (c) => { c.roots.find((root) => root.root_id === "MANAGED_INSTALLATION").backup_scope = "whole_data"; },
    (c) => { c.roots.find((root) => root.root_id === "MANAGED_INSTALLATION").path_template = "another/root"; },
    (c) => { maintenance(c).leaves.find((leaf) => leaf.leaf_id === "github-token").root_binding.root_id = "DATA"; },
    (c) => { maintenance(c).leaves.find((leaf) => leaf.leaf_id === "auth-refresh").preservation = "derived_with_authority"; },
    (c) => { maintenance(c).leaves.pop(); },
    (c) => { maintenance(c).leaves.push(structuredClone(maintenance(c).leaves[0])); },
    (c) => { c.owners[0].leaves[0].probe_binding.gap = "changed unrelated old owner"; },
    (c) => { c.source_bindings.find((source) => source.source_id === "s0189").sha256 = "f".repeat(64); },
    (c) => { c.source_bindings.find((source) => source.source_id === "s0315").sha256 = "f".repeat(64); },
    (c) => { c.source_bindings.find((source) => source.source_id === "s0316").path = "core/unapproved.py"; },
    (c) => { c.schema_version++; },
    (c) => { c.extra = true; },
  ]) {
    const changed = structuredClone(target); change(changed);
    assert.equal(reviewedManagedLegacyProjection(changed), null);
    assert.throws(() => classifyOwnerCatalogTransition(source, changed, identity), /transition_not_admitted/);
  }
});

test("managed declaration receipt accepts only its exact native scope and readonly unchanged-Data evidence", () => {
  const journal = { program_only_validation: { scope: REVIEWED_MANAGED_PROGRAM_SCOPE, data_snapshot_unchanged: true,
    owner_contracts_unchanged: false, authenticated_owner_readback_performed: false },
  read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [] } };
  const expected = { baselineBuildId: identity.sourceBuildId, baselineManifestSha256: identity.sourceManifestSha256,
    ownerCatalogTransition: REVIEWED_MANAGED_CATALOG_SCOPE };
  assert.equal(validateProgramOnlyValidation(journal, expected), REVIEWED_MANAGED_CATALOG_SCOPE);
  for (const change of [
    (j) => { j.program_only_validation.data_snapshot_unchanged = false; },
    (j) => { j.program_only_validation.owner_contracts_unchanged = true; },
    (j) => { j.program_only_validation.authenticated_owner_readback_performed = true; },
    (j) => { j.program_only_validation.scope = "whole_release_program_only_reviewed_a08_catalog_declaration"; },
    (j) => { j.read_only_inspection.read_only = false; },
    (j) => { j.read_only_inspection.supported = false; },
    (j) => { j.read_only_inspection.block_reasons = ["unproven external owner"]; },
    (j) => { delete j.read_only_inspection; },
  ]) { const changed = structuredClone(journal); change(changed); assert.throws(() => validateProgramOnlyValidation(changed, expected)); }
  for (const changed of [{ ...expected, baselineBuildId: "f".repeat(64) },
    { ...expected, baselineManifestSha256: "f".repeat(64) }, { ...expected, ownerCatalogTransition: "same_contract" }])
    assert.throws(() => validateProgramOnlyValidation(journal, changed));
});

test("managed declaration never turns a historical source catalog into a new target or a permanent later-version exception", () => {
  const candidate = { ...previous, build_id: "f".repeat(64), release_role: "update",
    activation: { ...previous.activation, validated_from_build_ids: [identity.sourceBuildId] } };
  assert.throws(() => validateManifest(candidate, candidate.build_id, identity.sourceBuildId), /maintenance_contract_invalid/);
  candidate.maintenance = { ...previous.maintenance, persistent_owner_catalog: target };
  validateManifest(candidate, candidate.build_id, identity.sourceBuildId);
  for (const ids of [[], [identity.sourceBuildId, "e".repeat(64)], [a08.build_id]])
    assert.throws(() => validateManifest({ ...candidate, activation: { ...candidate.activation, validated_from_build_ids: ids } }, candidate.build_id, identity.sourceBuildId));
  assert.equal(classifyOwnerCatalogTransition(target, structuredClone(target), identity), "same_contract");
});
