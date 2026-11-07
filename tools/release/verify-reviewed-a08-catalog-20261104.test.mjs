import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { gunzipSync } from "node:zlib";
import test from "node:test";
import { classifyOwnerCatalogTransition, isReviewedA08SourceCatalog, reviewedA08DeclarationDeltaMatches,
  REVIEWED_A08_CATALOG_SCOPE, REVIEWED_A08_PROGRAM_SCOPE, validateManifest, validateProgramOnlyValidation,
  REVIEWED_MANAGED_CATALOG_SCOPE, reviewedManagedLegacyProjection, validPersistentOwnerCatalog } from "./verify-internal-release-update.mjs";

const previous = JSON.parse(gunzipSync(await readFile(new URL("../../apps/yichen-maintenance/tests/fixtures/a08-20261104/yichen-release-manifest.json.gz", import.meta.url))));
const source = previous.maintenance.persistent_owner_catalog;
const target = JSON.parse(await readFile(new URL("../../architecture/persistent_owner_catalog.json", import.meta.url)));
const identity = { sourceBuildId: "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
  sourceManifestSha256: "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea" };

test("reviewed A08 classification binds the original complete catalog and both source pins without fixing a target build", () => {
  assert.equal(isReviewedA08SourceCatalog(source), true); assert.equal(validPersistentOwnerCatalog(source), false);
  assert.equal(classifyOwnerCatalogTransition(source, target, identity), REVIEWED_MANAGED_CATALOG_SCOPE);
  validateManifest(previous, identity.sourceBuildId, null, { verifiedManifestSha256: identity.sourceManifestSha256 });
  assert.throws(() => validateManifest(previous, identity.sourceBuildId, null), /maintenance_contract_invalid/);
  for (const field of ["sourceBuildId", "sourceManifestSha256"])
    assert.throws(() => classifyOwnerCatalogTransition(source, target, { ...identity, [field]: "f".repeat(64) }), /transition_not_admitted/);
  const changed = structuredClone(source); changed.source_bindings[0].sha256 = "e".repeat(64);
  assert.equal(isReviewedA08SourceCatalog(changed), false);
  assert.throws(() => classifyOwnerCatalogTransition(changed, target, identity), /transition_not_admitted/);
});

test("reviewed structural projection rejects every other owner, leaf, path, schema and old binding change", () => {
  const legacyTarget = reviewedManagedLegacyProjection(target);
  for (const change of [
    (c) => { c.owners.push({ owner: "unapproved.owner", leaves: [] }); },
    (c) => { c.owners.find((row) => row.owner === "beichen.multimedia").leaves.push({ leaf_id: "unapproved" }); },
    (c) => { c.owners.find((row) => row.owner === "beichen.multimedia").leaves[0].root_binding.paths.push("unapproved/{id}.bin"); },
    (c) => { c.schema_version++; },
    (c) => { c.owners[0].leaves[0].probe_binding.gap = "changed unrelated existing owner"; },
    (c) => { c.source_bindings.find((row) => row.source_id === "s0304").path = "core/unapproved.py"; },
    (c) => { c.source_bindings[0].value = 999; },
    (c) => { c.owners.find((row) => row.owner === "beichen.multimedia").leaves[0].format_descriptor = { kind: "unversioned_codec" }; },
    (c) => { c.owners.find((row) => row.owner === "beichen.data_chart").leaves.find((row) => row.leaf_id === "source-files").root_binding.paths.push("other/{hash}.json"); },
    (c) => { c.unknown_catalog_field = true; },
  ]) {
    const changedLegacy = structuredClone(legacyTarget); change(changedLegacy);
    assert.equal(reviewedA08DeclarationDeltaMatches(source, changedLegacy), false);
    const changed = structuredClone(target); change(changed);
    assert.throws(() => classifyOwnerCatalogTransition(source, changed, identity), /transition_not_admitted/);
  }
});

test("trusted code hash updates are distinct from structural changes and never accept a nonbundled target", () => {
  const changedLegacy = reviewedManagedLegacyProjection(target); changedLegacy.source_bindings[0].sha256 = "e".repeat(64);
  assert.equal(reviewedA08DeclarationDeltaMatches(source, changedLegacy), true);
  const changed = structuredClone(target); changed.source_bindings[0].sha256 = "e".repeat(64);
  assert.throws(() => classifyOwnerCatalogTransition(source, changed, identity), /transition_not_admitted/);
});

test("reviewed receipt keeps full Data and readonly-inspection gates and cannot claim identical owner declarations", () => {
  const expected = { baselineBuildId: identity.sourceBuildId, baselineManifestSha256: identity.sourceManifestSha256,
    ownerCatalogTransition: REVIEWED_A08_CATALOG_SCOPE };
  const journal = { program_only_validation: { scope: REVIEWED_A08_PROGRAM_SCOPE, data_snapshot_unchanged: true,
    owner_contracts_unchanged: false, authenticated_owner_readback_performed: false },
    read_only_inspection: { schema_version: 1, read_only: true, supported: true, block_reasons: [] } };
  assert.equal(validateProgramOnlyValidation(journal, expected), REVIEWED_A08_CATALOG_SCOPE);
  for (const change of [
    (j) => { j.program_only_validation.data_snapshot_unchanged = false; },
    (j) => { j.program_only_validation.owner_contracts_unchanged = true; },
    (j) => { j.program_only_validation.authenticated_owner_readback_performed = true; },
    (j) => { j.program_only_validation.scope = "whole_release_program_only_no_data_migration"; },
    (j) => { j.read_only_inspection.read_only = false; },
    (j) => { j.read_only_inspection.block_reasons.push("unproved owner"); },
    (j) => { delete j.read_only_inspection; },
  ]) { const changed = structuredClone(journal); change(changed); assert.throws(() => validateProgramOnlyValidation(changed, expected)); }
  assert.throws(() => validateProgramOnlyValidation(journal, { ...expected, baselineManifestSha256: "f".repeat(64) }));
});

test("fresh target validation and ordinary later same-contract classification do not use the A08 exception", () => {
  const fresh = structuredClone(previous); fresh.build_id = "d".repeat(64); fresh.release_role = "baseline";
  fresh.activation.validated_from_build_ids = []; fresh.maintenance.persistent_owner_catalog = target;
  validateManifest(fresh, fresh.build_id, null);
  assert.equal(classifyOwnerCatalogTransition(target, structuredClone(target), { sourceBuildId: "a".repeat(64), sourceManifestSha256: "b".repeat(64) }), "same_contract");
});
