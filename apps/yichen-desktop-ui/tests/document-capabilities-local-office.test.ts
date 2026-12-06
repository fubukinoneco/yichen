import assert from "node:assert/strict";
import test from "node:test";
import {
  resolveDocumentCapabilities,
  type DocumentDetection,
  type DocumentEngineEvidence,
  type DocumentSourcePermissions,
  type LocalOfficeSourceEvidence,
} from "../src/tools/document-capabilities/document-capabilities.js";

const fingerprint = { sha256: "a".repeat(64), byteLength: 4096 };
const detection: DocumentDetection = { format: "xlsx", container: "zip", verified: true, features: [], warnings: [] };
const source: DocumentSourcePermissions = { readable: true, writeAuthorized: true, actualWritable: true, fingerprint };

// Synthetic receipt fields exercise the capability predicate, not the real XLSX validator.
const evidence: LocalOfficeSourceEvidence = {
  format: "xlsx",
  profileId: "yichen.xlsx.scalar-cell-writeback.v1",
  sourceFingerprint: fingerprint,
  proof: {
    validatorVersion: "1.0.0",
    engine: "univer.sheets@1.2.0/snapshot-1",
    noEditOutputFingerprint: { sha256: "b".repeat(64), byteLength: 4096 },
    noEditSemanticDigest: "c".repeat(64),
    editedSemanticDigest: "c".repeat(64),
    immutablePartsDigest: "d".repeat(64),
    readonlyLayoutDigest: "e".repeat(64),
    changedCells: [],
    independentlyChecked: ["strict-opc-xml", "exceljs-cell-values", "native-model-projection"],
  },
};
const engines: DocumentEngineEvidence = { nativeOfficeAvailable: true, localOfficeSource: evidence };

test("local scalar profile enables only its source editing without pretending to be an Office service", () => {
  const capabilities = resolveDocumentCapabilities({ detection, source, engines, presentation: "full" });
  for (const action of ["read", "edit", "save", "full"] as const) assert.equal(capabilities.actions[action].enabled, true, action);
  for (const action of ["quick", "nativeObjects", "annotations", "pageOperations", "executeMacros"] as const) assert.equal(capabilities.actions[action].enabled, false, action);
  assert.equal(resolveDocumentCapabilities({ detection, source, engines, presentation: "read" }).actions.edit.reason, "readonly_projection");
});

test("local profile evidence is tied to current bytes, exact validator and independent proof", () => {
  const rejected: unknown[] = [
    { ...evidence, sourceFingerprint: { ...fingerprint, sha256: "f".repeat(64) } },
    { ...evidence, sourceFingerprint: { ...fingerprint, byteLength: 4097 } },
    { ...evidence, profileId: "future-profile" },
    { ...evidence, proof: undefined },
    { ...evidence, proof: null },
    { ...evidence, proof: { ...evidence.proof, validatorVersion: "2.0.0" } },
    { ...evidence, proof: { ...evidence.proof, engine: "other-engine" } },
    { ...evidence, proof: { ...evidence.proof, immutablePartsDigest: "" } },
    { ...evidence, proof: { ...evidence.proof, independentlyChecked: ["strict-opc-xml"] } },
    { status: "supported", format: "xlsx", profileId: evidence.profileId, sourceFingerprint: fingerprint },
  ];
  for (const localOfficeSource of rejected) {
    const result = resolveDocumentCapabilities({ detection, source, engines: { nativeOfficeAvailable: true, localOfficeSource: localOfficeSource as LocalOfficeSourceEvidence } });
    assert.equal(result.actions.save.enabled, false);
  }
  assert.equal(resolveDocumentCapabilities({ detection, source: { ...source, fingerprint: { sha256: "a".repeat(64), byteLength: 0 } }, engines }).actions.save.enabled, false);
  assert.equal(resolveDocumentCapabilities({ detection, source: { readable: true, writeAuthorized: true, actualWritable: true }, engines }).actions.save.enabled, false);
  assert.equal(resolveDocumentCapabilities({ detection, source, engines: { localOfficeSource: evidence } }).actions.save.reason, "engine_unavailable");
});

test("local Office source evidence never widens permissions, unsafe features or another format", () => {
  for (const [overrides, reason] of [
    [{ writeAuthorized: false }, "permission_denied"],
    [{ actualWritable: false }, "source_readonly"],
    [{ versionMatches: false }, "source_changed"],
    [{ readable: false }, "permission_denied"],
    [{ referenceValid: false }, "reference_expired"],
    [{ available: false }, "source_unavailable"],
    [{ artifact: true }, "read_only_artifact"],
  ] as const) {
    assert.equal(resolveDocumentCapabilities({ detection, source: { ...source, ...overrides }, engines }).actions.save.reason, reason);
  }
  for (const feature of ["macros", "signature", "protection", "external_links", "template"] as const) {
    assert.equal(resolveDocumentCapabilities({ detection: { ...detection, features: [feature] }, source, engines }).actions.save.enabled, false);
  }
  for (const format of ["pptx", "docx", "legacy_xls", "native_office"] as const) {
    const result = resolveDocumentCapabilities({ detection: { ...detection, format }, source, engines: { localOfficeSource: evidence } });
    assert.equal(result.actions.save.enabled, false, format);
  }
});

test("existing controlled-service and native Office evidence keep their original separate capabilities", () => {
  const service = resolveDocumentCapabilities({ detection, source, engines: { officeAvailable: true, officeFormat: "xlsx", originalRoundTripValidated: true, officeQuickEditing: true } });
  for (const action of ["edit", "save", "quick", "annotations", "pageOperations"] as const) assert.equal(service.actions[action].enabled, true, action);
  const native = resolveDocumentCapabilities({ detection: { ...detection, format: "native_office" }, source, engines: { nativeOfficeAvailable: true } });
  assert.equal(native.actions.save.enabled, true);
  assert.equal(native.actions.annotations.enabled, false);
  const text = resolveDocumentCapabilities({ detection: { ...detection, format: "plain_text", container: "text" }, source });
  assert.equal(text.actions.save.enabled, true);
});
