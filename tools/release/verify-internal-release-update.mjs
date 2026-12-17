import { createHash, randomBytes } from "node:crypto";
import { execFile } from "node:child_process";
import { constants, createReadStream, readFileSync } from "node:fs";
import { copyFile, lstat, mkdir, readFile, readdir, realpath, writeFile } from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep, toNamespacedPath } from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { invokeOwnerGovernance } from "../verify/isolated-owner-stages-20261104.mjs";
import { bindCopyObservationPaths, COPY_OBSERVATION_ENV, copyObservationExpectation, createCopyObservation } from "./observe-update-copy.mjs";

const MANIFEST = "yichen-release-manifest.json";
const HELPER = "runtime/maintenance/yichen-updater.exe";
const PENDING = "system/maintenance-pending.json";
const HEX = /^[a-f0-9]{64}$/;
const ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const INSTALLER_OUTCOMES = new Set(["committed", "committed_warning", "rolled_back", "blocked", "uncertain", "rejected"]);
const INSTALLER_ERROR_CODE = /^(?:maintenance|installer)\.[a-z][a-z0-9_]{0,119}$/;
const SENTINEL = "Synthetic Internal next-update preservation probe.\n";
const CATALOG_REFERENCE = JSON.parse(readFileSync(new URL("../../architecture/persistent_owner_catalog.json", import.meta.url), "utf8"));
const A07_BUILD_ID = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
const A07_MANIFEST_SHA256 = "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737";
const A07_SOURCE_CATALOG_SHA256 = "795e4799dd022a41c11249cda375c96d88ccea580dfac4c7c243958275a333d3";
const A08_BUILD_ID = "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8";
const A08_MANIFEST_SHA256 = "3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea";
const A09_BUILD_ID = "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73";
const A09_MANIFEST_SHA256 = "d2f50a55a90c6d0a50ebb157021db44e03786a5ae12a83a3f97584963b50dd0b";
const LEGACY_COMPANION = Object.freeze({ file_suffix: ".cpu-data.zip", length: 2269856480,
  sha256: "8fbb62e34562cfcf8df62a77cc50fe9f7cb5787dc0fd1d33169f87e6b88462dd" });
const A09_LINEAGE = Object.freeze([
  Object.freeze({ label: "a07", build: A07_BUILD_ID, manifest: A07_MANIFEST_SHA256,
    candidate: "build/yichen-internal-0.1.0-20261101-a07", installer: "build/yichen-internal-0.1.0-20261101-a07-setup.exe",
    installerSha: "181c2076191adac3d6d545c436bca4d198f65518d1bc1c917a2e5789620e7be0", length: 959048517 }),
  Object.freeze({ label: "a08", build: A08_BUILD_ID, manifest: A08_MANIFEST_SHA256,
    candidate: "build/yichen-internal-0.1.1-20261103-a08", installer: "build/yichen-internal-0.1.1-20261103-a08-setup.exe",
    installerSha: "11d81a9bba968299f53eed5e794989ab2ad36a7c49bd3cf8bcbd1e7b63b69d7d", length: 963865416 }),
  Object.freeze({ label: "a09", build: A09_BUILD_ID, manifest: A09_MANIFEST_SHA256,
    candidate: "build/yichen-internal-0.1.1-20261103-a09", installer: "build/yichen-internal-0.1.1-20261103-a09-a02-setup.exe",
    installerSha: "7b8bf842eab37a7279cd75b90d162c077d745f5365d5b7d7bb1fadb64e79f9f0", length: 963848716 }),
]);
const A09_LINEAGE_KIND = "internal_release_a09_lineage_step";
const A09_HISTORY_KIND = "internal_release_a09_reproduced_managed_history";
const A09_LINEAGE_AUTHORITY = Symbol("a09_lineage_authority");
const UPDATE_LAUNCH_LABEL = "actual-a02-exe-update";
const REVIEWED_A09_TARGET_CATALOG_SHA256 = "bebc7c3aa8040309fc7fa75b1af61ab091c2f79a11f9f848d2c3838525deabed";
const REQUIRED_SHORT_SCRIPTS = ["update.bat", "maintenance.ps1"];
const LEGACY_DEPENDENCY_SCRIPTS = ["check-deps.bat", "update-deps.bat"];
const SHORT_ROOT_SCRIPTS = [...REQUIRED_SHORT_SCRIPTS, ...LEGACY_DEPENDENCY_SCRIPTS];
const DESCRIPTOR_KEYS = ["schema_version", "installation_root", "data_root", "base_build_id", "active_build_id", "previous_build_id", "session_id"];
const SHORT_UPDATE_KIND = "internal_release_short_slot_update";
const A09_CATALOG_SCOPE = "a09_20261106_short_slot_declaration";
const A09_PROGRAM_SCOPE = "whole_release_program_only_reviewed_a09_short_slots";
export const MANAGED_NOTEBOOK_UPDATE_KIND = "internal_release_managed_notebook_update";
const TAURI_PERSISTENCE_PATH = "apps/yichen-desktop/src-tauri/tauri.conf.json";
const TAURI_PERSISTENCE_SELECTOR = "json:tauri-config-without-release-version";
const A07_WEBVIEW_SOURCE = { source_id: "s0005", path: TAURI_PERSISTENCE_PATH, selector: "json:document",
  sha256: "361f444938bda3cc356c48cd14fc1095b7734e8da88509a371e0c69c4d02d4e7" };
const A07_WEBVIEW_PROJECTION = { source_id: "s0005", path: TAURI_PERSISTENCE_PATH, selector: TAURI_PERSISTENCE_SELECTOR,
  sha256: "d94da70cc101c0ace5fae10f0ea388da43573b5190e35ba8f9ab7744e06c35ab" };
const A07_APPROVAL_SOURCE_TRANSITIONS = [
  { source_id: "s0247", path: "core/beichen_hub/application.py", selector: "python:items:method.BeichenApplication.__init__",
    previous_sha256: "6802610f96ed72e18de683d4dd42939c2be1af5b8614c6f31c4da13529280bc7",
    target_sha256: "b8c0e1ed153365eb4102b16f4c0ab3808cda623767daa6da5659c6727167db52" },
  { source_id: "s0252", path: "core/beichen_hub/capabilities/engineering/scope.py", selector: "python:items:class.EngineeringScopeResolver,class.ResolvedEngineeringPath",
    previous_sha256: "1551533e23119d8eb2331f3205a38d949e26ae19a4f45bc4a95fe0bd94fbb7d5",
    target_sha256: "36a804a0794e5b3d15b0c10be2c0f34a8ba964f5787bcb736a13a5d7e04dc300" },
  { source_id: "s0253", path: "core/beichen_hub/capabilities/engineering/provider.py", selector: "python:items:method.EngineeringCapabilityProvider.__init__",
    previous_sha256: "d4590009810a751cff21e57326f85be1ac653c10172f51c0464b91e9ace12239",
    target_sha256: "00579ea46758e0a715095140092df34da25c998ab02a02d1c81e5c7c94dc2276" },
];
const A07_MEME_SHA256 = "af4b2e121e876f191d7869acc97ef411c86712e2f64fbaaaf5448c7fc11c89b1";
const A07_MEME_SELECTOR = "python:items:definition._SCHEMA,method.MemeLibraryService.__init__,method.MemeLibraryService._attachment,method.MemeLibraryService._finish_snapshot,method.MemeLibraryService._initialize,method.MemeLibraryService._item,method.MemeLibraryService._persist_snapshot_request,method.MemeLibraryService.freeze_profile,method.MemeLibraryService.outgoing_path,method.MemeLibraryService.owns_snapshot_retention,method.MemeLibraryService.prepare_attachment,method.MemeLibraryService.read_outgoing,method.MemeLibraryService.select";
const DEFERRED_MEME_SCOPE = "a07_empty_meme_catalog_schema_0_to_1";
const DEFERRED_MEME_PROGRAM_SCOPE = "whole_release_program_only_deferred_empty_meme_initialization";
export const REVIEWED_A08_CATALOG_SCOPE = "a08_20261104_multimedia_chart_declaration";
export const REVIEWED_A08_PROGRAM_SCOPE = "whole_release_program_only_reviewed_a08_catalog_declaration";
export const REVIEWED_A08_SOURCE_CATALOG_SHA256 = "be140773b031d83eb1108979fff898ca9e6e0192940c33fe62273d0713b46ac9";
const T13_BUILD_ID = "598be239b78ad456a456b3f5b8c33d2dc0e08f4f5f63ab85f7cee05ff7ba015d";
const T13_MANIFEST_SHA256 = "edcd04ed0b5cbcc07834a9f10eff88037301d23bcdd7ca79132c139218936f0e";
export const REVIEWED_MANAGED_CATALOG_SCOPE = "managed_20261106_external_state_declaration";
export const REVIEWED_MANAGED_PROGRAM_SCOPE = "whole_release_program_only_reviewed_managed_state_declaration";
const REVIEWED_MANAGED_SOURCE_CATALOG_SHA256 = "0c5b6dcc4e2449c719aec657c76679e25b780b88dcfc8f09850bc7e696d34854";
const REVIEWED_MANAGED_TARGET_CATALOG_SHA256 = "799ea5ba2d9e4df41c238d9ed9a8a92b77c8bfa2347d52221951046baed99a90";
const REVIEWED_MANAGED_MEMORY_SOURCES = [
  ["s0189", "core/llm_core/local_deploy/sovits_contract.py", "python:module",
    "196cdc24e9a06141a17084f1210c82a3ae92a5ea2ad8749eacf4a4dbd82e23ee", "3cc5dba6a64097bc58669681d72acb9509d2025e7319ef1cdd5f4e5f4a927c69"],
  ["s0247", "core/beichen_hub/application.py", "python:items:method.BeichenApplication.__init__",
    "1952d4113662a2e41288cf7c91eb318b510cebb2a3dca205058562787fdee225", "c0af34680ad136b68fe978b13336a85bcda85932cc093a8b02a43ac36a9c0a79"],
];
const REVIEWED_MULTIMEDIA_OWNER = JSON.parse(readFileSync(new URL("../../apps/yichen-maintenance/src/manifest/a08-reviewed-multimedia-20261104.json", import.meta.url), "utf8"));
const REVIEWED_CHART_SOURCE_PATH = "artifacts/data-chart/{hash}/sources/{hash}.json";
const REVIEWED_ADDED_BINDINGS = [
  ["s0304", "core/beichen_hub/multimedia_toolkit/cache.py", "python:items:class.MaterialCache,function.caller_scope"],
  ["s0305", "core/beichen_hub/multimedia_toolkit/service.py", "python:items:class.MultimediaService,class._DeadlineContext"],
  ["s0306", "core/beichen_hub/multimedia_toolkit/provider.py", "python:items:method.MultimediaCapabilityProvider.__init__"],
  ["s0307", "core/beichen_hub/multimedia_toolkit/sources.py", "python:items:class.MediaSources,function._public_headers,function.download_public,function.validate_public_url"],
  ["s0308", "core/beichen_hub/multimedia_toolkit/subtitles.py", "python:items:function.parse_subtitles,function.seconds"],
];
// A measured fresh NSIS preparation took 1,474s before any cold-wait observation.
// These are observer bounds, not changes to helper cold-stop (180s), App exit,
// native HTTP (120s), or CPU speech inference product budgets. The original t15
// transaction committed after the former 60-minute observer had already left.
export const INSTALLER_OBSERVATION_BUDGETS = Object.freeze({ preparation_ms: 45 * 60_000,
  post_cold_commit_ms: 45 * 60_000, late_original_commit_ms: 135 * 60_000,
  measured_fresh_preparation_ms: 1_474_000, poll_ms: 1500 });
const runParserFile = promisify(execFile);
const RAW_WORKER_DERIVATION_PARSER = `import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1] + "/tools/release")
from derive_raw_worker_candidate import validate_derivation
result = validate_derivation(Path(sys.argv[2]), Path(sys.argv[3]), base_build_id=sys.argv[4], base_manifest_sha256=sys.argv[5], child_build_id=sys.argv[6], child_manifest_sha256=sys.argv[7], root=Path(sys.argv[1]))
print(json.dumps(result))
`;
const INSTALLER_DIAGNOSTIC_PARSER = `import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
try:
    from verify_internal_release_fresh import read_installer_diagnostic
    result = read_installer_diagnostic(Path(sys.argv[2]), expected_pid=int(sys.argv[3]), expected_exit=int(sys.argv[4]), expected_mode="update")
except Exception:
    print(json.dumps({"code": "release.installer_diagnostic_unproved"}))
    raise SystemExit(2)
print(json.dumps(result))
`;
const fail = (code) => { throw Object.assign(new Error(code), { gateCode: code }); };
const need = (condition, code) => { if (!condition) fail(code); };
export const pathKey = (path) => toNamespacedPath(resolve(path)).toLowerCase();
const samePath = (left, right) => typeof left === "string" && pathKey(left) === pathKey(right);
const hashBytes = (bytes) => createHash("sha256").update(bytes).digest("hex");
const inside = (root, path) => {
  const part = relative(root, path);
  return !!part && !isAbsolute(part) && part !== ".." && !part.startsWith(`..${sep}`);
};

function startupProtocol(expected) {
  const protocol = expected.startupProtocol ?? 1;
  need(protocol === 1 || protocol === 2, "internal_update.startup_protocol_invalid");
  return protocol;
}

const exactA09 = (build, manifest) => build === A09_BUILD_ID && manifest === A09_MANIFEST_SHA256;
const a09Handoff = (expected) => startupProtocol(expected) === 2 && exactA09(expected.baselineBuildId, expected.baselineManifestSha256);
const lineageExistingOwner = (expected) => expected.a09LineageStep === "a09" || Boolean(expected.a09History);
const lineageStep = (expected) => {
  if (expected.a09LineageStep === undefined) return null;
  const index = A09_LINEAGE.findIndex(({ label }) => label === expected.a09LineageStep);
  need(index > 0 && startupProtocol(expected) === 1 && !expected.managedSource && !expected.ownerHooks && !expected.a09History,
    "internal_update.a09_lineage_step_invalid");
  const source = A09_LINEAGE[index - 1], target = A09_LINEAGE[index];
  need(expected.baselineBuildId === source.build && expected.baselineManifestSha256 === source.manifest
    && expected.buildId === target.build && expected.manifestSha256 === target.manifest && expected.installerSha256 === target.installerSha,
  "internal_update.a09_lineage_step_invalid");
  return { source, target };
};

export function releaseSlot(installation, build, protocol) {
  need(typeof build === "string" && build.length === 64 && HEX.test(build) && [1, 2].includes(protocol),
    "internal_update.release_slot_binding_invalid");
  return resolve(installation, protocol === 2 ? ".r" : "releases", protocol === 2 ? build.slice(0, 16) : build);
}

export function parseArguments(args) {
  const required = ["--fresh-receipt", "--baseline-build-id", "--baseline-manifest-sha256", "--candidate-root",
    "--installer", "--expected-build-id", "--expected-manifest-sha256", "--expected-installer-sha256", "--evidence-root"];
  const managedParameters = ["--managed-original-receipt", "--managed-original-sha256", "--managed-supplement-receipt",
    "--managed-supplement-sha256", "--managed-settlement-receipt", "--managed-settlement-sha256"];
  const flags = ["--execute-reviewed-update", "--managed-source", "--short-slots", "--reproduce-a09-history"];
  const values = new Map();
  for (let index = 0; index < args.length; index++) {
    const name = args[index];
    need([...required, ...managedParameters, ...flags, "--owner-hooks", "--fresh-receipt-sha256", "--lineage-temporary-root"].includes(name),
      "internal_update.unknown_argument");
    need(!values.has(name), "internal_update.duplicate_argument");
    if (flags.includes(name)) values.set(name, true);
    else {
      const value = args[++index];
      need(typeof value === "string" && !value.startsWith("--"), "internal_update.missing_argument_value");
      values.set(name, value);
    }
  }
  need(values.get("--execute-reviewed-update") === true, "internal_update.explicit_execute_required");
  for (const name of required) need(values.has(name), "internal_update.missing_argument");
  for (const name of ["--baseline-build-id", "--baseline-manifest-sha256", "--expected-build-id",
    "--expected-manifest-sha256", "--expected-installer-sha256"])
    need(HEX.test(values.get(name)), "internal_update.explicit_seal_required");
  need(values.get("--baseline-build-id") !== values.get("--expected-build-id"), "internal_update.distinct_next_build_required");
  const managedSource = values.get("--managed-source") === true;
  const shortSlots = values.get("--short-slots") === true;
  need(!(shortSlots && managedSource), "internal_update.managed_source_arguments_invalid");
  need(managedSource ? managedParameters.every((name) => values.has(name)) && !values.has("--owner-hooks")
    : managedParameters.every((name) => !values.has(name)), "internal_update.managed_source_arguments_invalid");
  if (managedSource) for (const name of managedParameters.filter((name) => name.endsWith("-sha256")))
    need(HEX.test(values.get(name)), "internal_update.explicit_seal_required");
  const reproduceA09History = values.has("--reproduce-a09-history");
  const freshReceiptSha256 = values.get("--fresh-receipt-sha256");
  need(reproduceA09History ? shortSlots && !managedSource && !values.has("--owner-hooks")
    && exactA09(values.get("--baseline-build-id"), values.get("--baseline-manifest-sha256")) && HEX.test(freshReceiptSha256 ?? "")
    : freshReceiptSha256 === undefined && !values.has("--lineage-temporary-root"), "internal_update.a09_lineage_arguments_invalid");
  return { freshReceipt: values.get("--fresh-receipt"), baselineBuildId: values.get("--baseline-build-id"),
    baselineManifestSha256: values.get("--baseline-manifest-sha256"), candidateRoot: values.get("--candidate-root"),
    installer: values.get("--installer"), evidenceRoot: values.get("--evidence-root"), ownerHooks: values.get("--owner-hooks"),
    buildId: values.get("--expected-build-id"), manifestSha256: values.get("--expected-manifest-sha256"),
    installerSha256: values.get("--expected-installer-sha256"), ...(shortSlots ? { startupProtocol: 2 } : {}),
    ...(reproduceA09History ? { reproduceA09History, freshReceiptSha256,
      ...(values.has("--lineage-temporary-root") ? { lineageTemporaryRoot: values.get("--lineage-temporary-root") } : {}) } : {}),
    ...(managedSource ? { managedSource: {
      original: { path: values.get("--managed-original-receipt"), sha256: values.get("--managed-original-sha256") },
      supplement: { path: values.get("--managed-supplement-receipt"), sha256: values.get("--managed-supplement-sha256") },
      settlement: { path: values.get("--managed-settlement-receipt"), sha256: values.get("--managed-settlement-sha256") },
    } } : {}) };
}

function freshPathsFor(workspace, expected) {
  const root = resolve(workspace, expected.evidenceRoot);
  const installation = resolve(expected.installation);
  need(inside(resolve(workspace, ".validation"), root) && inside(resolve(workspace, ".validation"), installation),
    "internal_update.path_outside_owned_roots");
  const freshReceipt = resolve(workspace, expected.freshReceipt);
  const fixtureRoot = dirname(freshReceipt);
  need(samePath(installation, resolve(fixtureRoot, "installed-baseline")), "internal_update.fresh_installation_binding_invalid");
  return { workspace: resolve(workspace), root, fixtureRoot, freshReceipt, installation, data: resolve(installation, "data") };
}

export function pathsFor(workspace, expected) {
  const source = freshPathsFor(workspace, expected);
  const candidate = resolve(workspace, expected.candidateRoot), installer = resolve(workspace, expected.installer);
  need(inside(resolve(workspace, "build"), candidate) && inside(resolve(workspace, "build"), installer),
    "internal_update.path_outside_owned_roots");
  const backup = resolve(source.root, "backup");
  return { ...source, candidate, backup, installer, receipt: resolve(backup, "installer-preview.json"),
    result: resolve(backup, "installer-result.json"), started: resolve(backup, "installer-result.started.json") };
}

async function absent(path) {
  try { await lstat(path); return false; }
  catch (error) { if (error.code === "ENOENT") return true; throw error; }
}

async function ordinary(path, kind, counters) {
  const stat = await lstat(path);
  counters.path_lstat_calls++;
  need(!stat.isSymbolicLink() && (kind === "directory" ? stat.isDirectory() : stat.isFile()), "internal_update.ordinary_path_required");
  if (kind === "file") need(stat.nlink === 1, "internal_update.file_alias_rejected");
  need(samePath(await realpath(path), path), "internal_update.redirected_path");
  counters.path_realpath_calls++;
  return stat;
}

async function ordinaryChain(root, path, counters) {
  need(samePath(root, path) || inside(root, path), "internal_update.path_outside_scope");
  const parts = relative(root, path).split(sep).filter(Boolean);
  await ordinary(root, "directory", counters);
  let next = root;
  for (const part of parts) { next = resolve(next, part); await ordinary(next, "directory", counters); }
}

async function jsonFile(path, counters, limit = 2 * 1024 * 1024) {
  const stat = await ordinary(path, "file", counters);
  need(stat.size > 0 && stat.size <= limit, "internal_update.json_size_invalid");
  counters.json_reads++;
  return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(await readFile(path)).replace(/^\uFEFF/, ""));
}

async function fileHash(path, counters) {
  const hash = createHash("sha256");
  for await (const part of createReadStream(path)) hash.update(part);
  counters.file_sha256_calls++;
  return hash.digest("hex");
}

export function validateManifest(manifest, buildId, approvedFrom, { verifiedManifestSha256 = null, managedSourceActivation = null,
  protocol = 1, legacyA09Source = false } = {}) {
  need(manifest?.schema_version === 2 && manifest.product === "\u6613\u8fb0" && /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?$/.test(manifest.version)
    && manifest.platform === "windows-x86_64" && manifest.executable === "yichen.exe" && manifest.data_directory === "data"
    && manifest.build_id === buildId && manifest.package_profile === "internal" && manifest.release_channel === "internal"
    && (approvedFrom ? ["upgrade_probe", "update"].includes(manifest.release_role) : ["baseline", "update"].includes(manifest.release_role))
    && manifest.distribution === "portable-release" && ["not-staged", "embedded"].includes(manifest.model_assets)
    && manifest.temporary_auth_bypass_capable === false, "internal_update.sealed_normal_auth_candidate_required");
  need([1, 2].includes(protocol) && !(protocol === 2 && managedSourceActivation)
    && (!legacyA09Source || protocol === 1 && !approvedFrom && exactA09(buildId, verifiedManifestSha256))
    && manifest.activation?.schema_version === 1 && manifest.activation.startup_protocol === protocol
    && manifest.activation.selection === "whole_release" && manifest.activation.maintenance_policy === "program_only_no_migration"
    && manifest.maintenance?.schema_version === 3 && manifest.maintenance.helper === HELPER
    && manifest.maintenance.owner_schema_matrix != null && validPersistentOwnerMatrix(manifest.maintenance.sidecar_schema_matrix)
    && (buildId === A07_BUILD_ID
      ? !approvedFrom && verifiedManifestSha256 === A07_MANIFEST_SHA256
        && catalogDigest(manifest.maintenance.persistent_owner_catalog) === A07_SOURCE_CATALOG_SHA256
      : legacyA09Source ? isReviewedA08SourceCatalog(manifest.maintenance.persistent_owner_catalog)
      : validPersistentOwnerCatalog(manifest.maintenance.persistent_owner_catalog)
      || !approvedFrom && buildId === A08_BUILD_ID && verifiedManifestSha256 === A08_MANIFEST_SHA256
        && isReviewedA08SourceCatalog(manifest.maintenance.persistent_owner_catalog)
      || !approvedFrom && buildId === T13_BUILD_ID && verifiedManifestSha256 === T13_MANIFEST_SHA256
        && isReviewedT13SourceCatalog(manifest.maintenance.persistent_owner_catalog)),
  "internal_update.maintenance_contract_invalid");
  if (approvedFrom) {
    if (managedSourceActivation) need(managedSourceActivation.base_build_id === A07_BUILD_ID
      && managedSourceActivation.active_build_id === A08_BUILD_ID && approvedFrom === A08_BUILD_ID
      && isDeepStrictEqual(manifest.activation.validated_from_build_ids, [A07_BUILD_ID, A08_BUILD_ID]),
    "internal_update.managed_supported_sources_invalid");
    else need(isDeepStrictEqual(manifest.activation.validated_from_build_ids, [approvedFrom]), "internal_update.only_a01_from_allowed");
  }
  need(Array.isArray(manifest.program_files) && manifest.program_files.length > 0 && manifest.program_files.length <= 250_000,
    "internal_update.program_inventory_invalid");
  const entries = new Map();
  for (const entry of manifest.program_files) {
    need(validMember(entry?.path) && !unadmittedToolLocalState(entry.path) && HEX.test(entry.sha256) && Number.isSafeInteger(entry.size_bytes) && entry.size_bytes >= 0
      && !entries.has(entry.path.toLowerCase()) && !["data", "releases", ".r", "active-release.json", MANIFEST.toLowerCase()].includes(entry.path.toLowerCase().split("/")[0]),
    "internal_update.program_inventory_invalid");
    entries.set(entry.path.toLowerCase(), entry);
  }
  need(entries.get("yichen.exe")?.size_bytes > 0 && entries.get(HELPER)?.size_bytes > 0, "internal_update.launch_members_missing");
  if (protocol === 2) {
    const required = LEGACY_DEPENDENCY_SCRIPTS.some((name) => entries.has(name)) ? SHORT_ROOT_SCRIPTS : REQUIRED_SHORT_SCRIPTS;
    need(required.every((name) => entries.get(name)?.path === name && entries.get(name).size_bytes > 0),
      "internal_update.short_launch_members_missing");
  }
  return entries;
}

export function validateProbeProgramPair(baseline, probe) {
  const changed = !isDeepStrictEqual([...baseline.program_files].sort((left, right) => left.path.localeCompare(right.path)),
    [...probe.program_files].sort((left, right) => left.path.localeCompare(right.path)));
  if (probe.release_role === "update") {
    need(baseline.model_assets === probe.model_assets, "internal_update.model_asset_profile_changed");
  } else {
    need(baseline.version === probe.version && baseline.model_assets === probe.model_assets && !changed,
      "internal_update.same_version_same_code_probe_required");
  }
  return changed;
}

function validPersistentOwnerMatrix(matrix) {
  const expected = [
    ["beichen.runtime_state", "sqlite", "runtime_state"],
    ["yichen.component_instance_metadata", "json", "component_instance_metadata"],
    ["yichen.component_user_data.document", "chunked_files", "document"],
    ["yichen.multimedia", "json", "playlists"],
    ["yichen.notebook", "sqlite", "notebook"],
    ["yichen.personal_pixel_room", "sqlite", "personal_pixel_room"],
    ["yichen.research_reader", "json", "research_reader_state"],
    ["yichen.transfer.conversation_receive_cache", "json", "receive_cache"],
    ["yichen.transfer.conversation_submitted_media", "json", "submitted_media"],
  ];
  return matrix != null && Object.keys(matrix).sort().join(",") === "families,schema_version"
    && matrix.schema_version === 2 && Array.isArray(matrix.families) && matrix.families.length === expected.length
    && matrix.families.every((family, index) => family != null
      && Object.keys(family).sort().join(",") === "engine,owner,schema_name,target_version"
      && [family.owner, family.engine, family.schema_name].every((value, part) => value === expected[index][part])
      && Number.isInteger(family.target_version) && family.target_version > 0 && family.target_version <= 0xffffffff);
}

const exactKeys = (object, keys) => object != null && typeof object === "object" && !Array.isArray(object)
  && Object.keys(object).sort().join(",") === [...keys].sort().join(",");
const sortedUnique = (values, nonempty = true) => Array.isArray(values) && (!nonempty || values.length > 0)
  && values.every((value, index) => typeof value === "string" && value.length > 0 && (index === 0 || values[index - 1] < value));
const catalogId = (value) => typeof value === "string" && /^[a-z][a-z0-9_.-]{0,127}$/.test(value);
const boundedText = (value, maximum) => typeof value === "string" && value.length > 0
  && typeof value.isWellFormed === "function" && value.isWellFormed() && Buffer.byteLength(value, "utf8") <= maximum;
const documentNamespacePaths = new Set([
  "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json",
  "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json",
  "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin",
]);
const catalogPath = (value) => {
  if (!boundedText(value, 512) || /[\\:\0*?<>|]/.test(value)
    || value.startsWith("/") || value.split("/").some((part) => ["", ".", ".."].includes(part))) return false;
  if (value.includes("{namespace}") && !documentNamespacePaths.has(value)) return false;
  if (value.includes("{prefix}") && value !== "conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json") return false;
  const fields = new Set(["person", "workspace", "member_hex", "instance_digest", "component", "file", "hash",
    "binding", "owner", "session", "provider", "id", "storage_key", "filename", "account",
    "credential_id", "credential_revision", "owner_sha256", "binding_sha256", "namespace", "prefix"]);
  return [...value.matchAll(/\{([^{}]*)\}/g)].every((match) => fields.has(match[1]))
    && !/[{}]/.test(value.replace(/\{[^{}]*\}/g, ""));
};
const sourceSelector = (value) => typeof value === "string" && /^(?:rust:(?:module|(?:const|definition|struct|enum|fn|impl):[A-Za-z_][A-Za-z_0-9]*|items:[A-Za-z_][A-Za-z_0-9.,]*)|python:(?:module|(?:class|function|assignment|definition):[A-Za-z_][A-Za-z_0-9]*|items:[A-Za-z_][A-Za-z_0-9.,]*|literal-field:[A-Za-z_][A-Za-z_0-9]*\.[A-Za-z_][A-Za-z_0-9]*)|typescript:(?:module|(?:declaration|literal):[A-Za-z_$][A-Za-z0-9_$]*|items:[A-Za-z_$][A-Za-z0-9_$,]*)|json:(?:document|tauri-config-without-release-version)|sql:document)$/.test(value);

export function validPersistentOwnerCatalog(catalog) {
  if (!exactKeys(catalog, ["schema_version", "product", "coverage_profile", "roots", "source_bindings", "owners"])
    || catalog.schema_version !== 1 || catalog.product !== "yichen" || catalog.coverage_profile !== "persistent-owners-20261026"
    || !Array.isArray(catalog.roots) || !Array.isArray(catalog.source_bindings) || !catalog.source_bindings.length
    || catalog.source_bindings.length > 2048 || !Array.isArray(catalog.owners) || !catalog.owners.length || catalog.owners.length > 256) return false;
  const sources = new Map();
  const sourcePaths = new Set(["architecture", "apps", "crates", "core", "components"]);
  for (const source of catalog.source_bindings) {
    if (!(exactKeys(source, ["source_id", "path", "selector", "sha256"]) || exactKeys(source, ["source_id", "path", "selector", "sha256", "value"]))
      || !catalogId(source.source_id) || !catalogPath(source.path) || source.path.includes("{") || !sourcePaths.has(source.path.split("/")[0])
      || source.path.split("/").some((part) => ["tests", "fixtures", "data", "runtime_state", "node_modules", "target"].includes(part))
      || !sourceSelector(source.selector) || !HEX.test(source.sha256)
      || source.selector === TAURI_PERSISTENCE_SELECTOR && (source.source_id !== "s0005" || source.path !== TAURI_PERSISTENCE_PATH)) return false;
    if (Object.hasOwn(source, "value")) {
      const values = Array.isArray(source.value) ? source.value : [source.value];
      if (!values.length || !(values.every((item) => boundedText(item, 128))
        || values.every((item) => Number.isInteger(item) && item > 0 && item <= 0xffffffff))) return false;
    }
    sources.set(source.source_id, source);
  }
  if (!sortedUnique(catalog.source_bindings.map((source) => source.source_id))) return false;
  const footprint = (source) => Object.fromEntries(["source_id", "path", "selector", "value"]
    .filter((key) => Object.hasOwn(source, key)).map((key) => [key, source[key]]));
  if (!isDeepStrictEqual(catalog.source_bindings.map(footprint), CATALOG_REFERENCE.source_bindings.map(footprint))) return false;
  const used = new Set();
  const refs = (values, nonempty = true) => {
    if (!sortedUnique(values, nonempty) || values.some((value) => !sources.has(value))) return false;
    for (const value of values) used.add(value);
    return true;
  };
  const format = (descriptor, depth = 0) => {
    if (!descriptor || typeof descriptor !== "object" || depth >= 8) return false;
    const { kind } = descriptor;
    if (["integer", "literal"].includes(kind)) {
      if (!exactKeys(descriptor, ["kind", "read_versions", "write_versions", "source_bindings"])) return false;
      const validVersions = (values) => Array.isArray(values) && values.length > 0 && values.every((value, index) =>
        (kind === "integer" ? Number.isInteger(value) && value > 0 && value <= 0xffffffff : boundedText(value, 128))
        && (index === 0 || values[index - 1] < value));
      if (!validVersions(descriptor.read_versions) || !validVersions(descriptor.write_versions)
        || !descriptor.write_versions.every((value) => descriptor.read_versions.includes(value)) || !refs(descriptor.source_bindings)) return false;
      return descriptor.source_bindings.every((id) => !Object.hasOwn(sources.get(id), "value")
        || [sources.get(id).value].flat().every((value) => descriptor.read_versions.includes(value)));
    }
    if (kind === "tuple") return exactKeys(descriptor, ["kind", "fields"]) && Array.isArray(descriptor.fields)
      && sortedUnique(descriptor.fields.map((field) => field?.name)) && descriptor.fields.every((field) =>
        exactKeys(field, ["name", "descriptor"]) && catalogId(field.name) && format(field.descriptor, depth + 1));
    if (kind === "external_format") return exactKeys(descriptor, ["kind", "name"]) && boundedText(descriptor.name, 128);
    return ["unversioned_codec", "opaque_bytes"].includes(kind) && exactKeys(descriptor, ["kind"]);
  };
  if (!isDeepStrictEqual(catalog.roots, CATALOG_REFERENCE.roots)) return false;
  for (const root of catalog.roots) if (!exactKeys(root, ["root_id", "backup_scope", "path_template", "construction_sources"])
    || !catalogPath(root.path_template) || !refs(root.construction_sources)) return false;
  const reference = new Map(CATALOG_REFERENCE.owners.flatMap((owner) => owner.leaves.map((leaf) => [`${owner.owner}/${leaf.leaf_id}`, leaf])));
  const leaves = new Map();
  const scopes = new Set(["data_root", "person", "workspace", "identity_sidecar", "instance", "member_projection", "system", "portable", "os_user", "webview_origin", "app_local", "installation"]);
  const preservation = new Set(["authoritative", "pending_responsibility", "portable_import", "opaque_authority", "derived_with_authority", "historical_readonly"]);
  const shape = (descriptor) => [descriptor.kind, descriptor.kind === "tuple"
    ? descriptor.fields.map((field) => [field.name, shape(field.descriptor)]) : descriptor.source_bindings];
  if (!sortedUnique(catalog.owners.map((owner) => owner?.owner))) return false;
  for (const owner of catalog.owners) {
    if (!exactKeys(owner, ["owner", "leaves"]) || !catalogId(owner.owner) || !Array.isArray(owner.leaves) || owner.leaves.length > 256
      || !sortedUnique(owner.leaves.map((leaf) => leaf?.leaf_id))) return false;
    const byId = new Map(owner.leaves.map((leaf) => [leaf.leaf_id, leaf]));
    for (const leaf of owner.leaves) {
      if (!exactKeys(leaf, ["leaf_id", "parent", "root_binding", "scope_binding", "writer_bindings", "reader_bindings", "format_descriptor",
        "codec_bindings", "dependencies", "preservation", "probe_binding", "admission_status"]) || !catalogId(leaf.leaf_id)) return false;
      const key = `${owner.owner}/${leaf.leaf_id}`;
      const baseline = reference.get(key);
      const root = leaf.root_binding;
      if (!baseline || !exactKeys(root, ["root_id", "paths", "construction_sources"]) || root.root_id !== baseline.root_binding.root_id
        || leaf.scope_binding !== baseline.scope_binding || leaf.parent !== baseline.parent || !isDeepStrictEqual(leaf.dependencies, baseline.dependencies)
        || leaf.admission_status !== baseline.admission_status || leaf.preservation !== baseline.preservation
        || !["same_contract_only", "not_composed"].includes(leaf.admission_status)
        || !isDeepStrictEqual(root, baseline.root_binding)
        || !isDeepStrictEqual(leaf.writer_bindings, baseline.writer_bindings) || !isDeepStrictEqual(leaf.reader_bindings, baseline.reader_bindings)
        || !isDeepStrictEqual(leaf.codec_bindings, baseline.codec_bindings)
        || !scopes.has(leaf.scope_binding) || !preservation.has(leaf.preservation) || !sortedUnique(root.paths) || !root.paths.every(catalogPath)
        || !refs(root.construction_sources) || !refs(leaf.writer_bindings, !["portable_import", "historical_readonly"].includes(leaf.preservation))
        || !refs(leaf.reader_bindings) || !refs(leaf.codec_bindings) || !format(leaf.format_descriptor)
        || !isDeepStrictEqual(shape(leaf.format_descriptor), shape(baseline.format_descriptor))
        || !sortedUnique(leaf.dependencies, false) || !exactKeys(leaf.probe_binding, ["reader_bindings", "runtime_status", "gap"])
        || !isDeepStrictEqual(leaf.probe_binding.reader_bindings, baseline.probe_binding.reader_bindings)
        || !refs(leaf.probe_binding.reader_bindings) || leaf.probe_binding.runtime_status !== "not_runtime_verified"
        || !boundedText(leaf.probe_binding.gap, 512)) return false;
      const seen = new Set([leaf.leaf_id]);
      let parent = leaf.parent;
      while (parent !== null) {
        if (typeof parent !== "string" || !byId.has(parent) || seen.has(parent)) return false;
        seen.add(parent); parent = byId.get(parent).parent;
      }
      leaves.set(key, leaf);
    }
  }
  return leaves.size === reference.size && used.size === sources.size && [...leaves.values()].every((leaf) => leaf.dependencies.every((dependency) =>
    dependency.startsWith("root:") && catalog.roots.some((root) => root.root_id === dependency.slice(5))
      || dependency.startsWith("leaf:") && leaves.has(dependency.slice(5))));
}

function validMember(path) {
  return typeof path === "string" && path.length > 0 && !path.includes("\\") && !path.includes(":") && !path.includes("\0")
    && !path.startsWith("/") && path.split("/").every((part) => part && part !== "." && part !== "..");
}

function isA07EmptyMemeCatalogTransition(previous, target) {
  if (!validPersistentOwnerCatalog(target)
    || !exactKeys(previous, ["schema_version", "product", "coverage_profile", "roots", "source_bindings", "owners"])
    || previous.schema_version !== target.schema_version || previous.product !== target.product
    || previous.coverage_profile !== target.coverage_profile || !isDeepStrictEqual(previous.roots, target.roots)
    || !Array.isArray(previous.source_bindings) || previous.source_bindings.length + 1 !== target.source_bindings.length
    || !Array.isArray(previous.owners) || previous.owners.length !== target.owners.length) return false;
  const currentMeme = CATALOG_REFERENCE.owners.find((owner) => owner.owner === "beichen.memes");
  if (!isDeepStrictEqual(target.owners.find((owner) => owner.owner === "beichen.memes"), currentMeme)) return false;
  for (const id of ["s0005", "s0071", "s0247", "s0252", "s0253", "s0303"]) if (!isDeepStrictEqual(target.source_bindings.find((source) => source.source_id === id),
    CATALOG_REFERENCE.source_bindings.find((source) => source.source_id === id))) return false;
  if (target.source_bindings.find((source) => source.source_id === "s0303")?.value !== 1) return false;
  const targets = target.source_bindings.filter((source) => source.source_id !== "s0303");
  for (let index = 0; index < previous.source_bindings.length; index++) {
    const old = previous.source_bindings[index];
    const next = targets[index];
    if (old?.source_id !== next?.source_id) return false;
    if (old.source_id === "s0005") {
      if (!isDeepStrictEqual(old, A07_WEBVIEW_SOURCE) || !isDeepStrictEqual(next, A07_WEBVIEW_PROJECTION)) return false;
    } else if (old.source_id === "s0071") {
      if (!exactKeys(old, ["source_id", "path", "selector", "sha256"]) || old.path !== "core/beichen_hub/memes/service.py"
        || old.selector !== A07_MEME_SELECTOR || old.sha256 !== A07_MEME_SHA256) return false;
    } else if (A07_APPROVAL_SOURCE_TRANSITIONS.some((binding) => binding.source_id === old.source_id)) {
      const { source_id, path, selector, previous_sha256, target_sha256 } = A07_APPROVAL_SOURCE_TRANSITIONS.find((binding) => binding.source_id === old.source_id);
      if (!isDeepStrictEqual(old, { source_id, path, selector, sha256: previous_sha256 })
        || !isDeepStrictEqual(next, { source_id, path, selector, sha256: target_sha256 })) return false;
    } else if (!isDeepStrictEqual(old, next)) return false;
  }
  for (let index = 0; index < previous.owners.length; index++) {
    const old = previous.owners[index];
    const next = target.owners[index];
    if (old?.owner !== "beichen.memes") {
      if (!isDeepStrictEqual(old, next)) return false;
      continue;
    }
    if (!exactKeys(old, ["owner", "leaves"]) || next?.owner !== old.owner || !Array.isArray(old.leaves) || old.leaves.length !== next.leaves.length) return false;
    for (let leafIndex = 0; leafIndex < old.leaves.length; leafIndex++) {
      const before = old.leaves[leafIndex];
      const after = next.leaves[leafIndex];
      if (before?.leaf_id !== "catalog-and-json") {
        if (!isDeepStrictEqual(before, after)) return false;
        continue;
      }
      const { format_descriptor, ...metadata } = before;
      const { format_descriptor: nextFormat, ...nextMetadata } = after;
      if (!isDeepStrictEqual(format_descriptor, { kind: "unversioned_codec" }) || nextFormat.kind !== "tuple"
        || !isDeepStrictEqual(metadata, nextMetadata)) return false;
    }
  }
  return true;
}

export function classifyOwnerCatalogTransition(previous, target, { sourceBuildId, sourceManifestSha256, sourceProtocol = 1, targetProtocol = 1 } = {}) {
  if (sourceProtocol !== targetProtocol) {
    need(sourceProtocol === 1 && targetProtocol === 2 && exactA09(sourceBuildId, sourceManifestSha256)
      && isReviewedA08SourceCatalog(previous) && isDeepStrictEqual(target, CATALOG_REFERENCE)
      && catalogDigest(target) === REVIEWED_A09_TARGET_CATALOG_SHA256 && validPersistentOwnerCatalog(target),
    "internal_update.owner_catalog_transition_not_admitted");
    return A09_CATALOG_SCOPE;
  }
  if (isDeepStrictEqual(previous, target) && validPersistentOwnerCatalog(target)) return "same_contract";
  need(sourceProtocol === 1 && targetProtocol === 1, "internal_update.owner_catalog_transition_not_admitted");
  if (isReviewedManagedSourceIdentity(sourceBuildId, sourceManifestSha256)
    && isDeepStrictEqual(target, CATALOG_REFERENCE) && validPersistentOwnerCatalog(target)) {
    const projected = reviewedManagedLegacyProjection(target);
    if (projected && (sourceBuildId === T13_BUILD_ID && isReviewedT13SourceCatalog(previous) && isDeepStrictEqual(previous, projected)
      || sourceBuildId === A08_BUILD_ID && reviewedA08DeclarationDeltaMatches(previous, projected))) return REVIEWED_MANAGED_CATALOG_SCOPE;
  }
  if (sourceBuildId === A08_BUILD_ID && sourceManifestSha256 === A08_MANIFEST_SHA256
    && isDeepStrictEqual(target, CATALOG_REFERENCE) && validPersistentOwnerCatalog(target)
    && reviewedA08DeclarationDeltaMatches(previous, target)) return REVIEWED_A08_CATALOG_SCOPE;
  need(sourceBuildId === A07_BUILD_ID && sourceManifestSha256 === A07_MANIFEST_SHA256
    && isA07EmptyMemeCatalogTransition(previous, target), "internal_update.owner_catalog_transition_not_admitted");
  return DEFERRED_MEME_SCOPE;
}

const canonicalCatalog = (value) => Array.isArray(value) ? value.map(canonicalCatalog) : value && typeof value === "object"
  ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, canonicalCatalog(value[key])])) : value;
const catalogDigest = (catalog) => catalog == null ? null : hashBytes(JSON.stringify(canonicalCatalog(catalog)));
const isReviewedManagedSourceIdentity = (build, manifest) => build === T13_BUILD_ID && manifest === T13_MANIFEST_SHA256
  || build === A08_BUILD_ID && manifest === A08_MANIFEST_SHA256;
export function isReviewedT13SourceCatalog(catalog) {
  return catalogDigest(catalog) === REVIEWED_MANAGED_SOURCE_CATALOG_SHA256;
}
export function reviewedManagedLegacyProjection(target) {
  if (catalogDigest(target) !== REVIEWED_MANAGED_TARGET_CATALOG_SHA256) return null;
  const projected = structuredClone(target);
  projected.roots = projected.roots.filter((root) => root.root_id !== "MANAGED_INSTALLATION");
  projected.owners = projected.owners.filter((owner) => owner.owner !== "yichen.maintenance");
  const added = new Set(["s0309", "s0310", "s0311", "s0312", "s0313", "s0314", "s0315", "s0316", "s0317"]);
  projected.source_bindings = projected.source_bindings.filter((source) => !added.has(source.source_id));
  for (const [id, path, selector, before, after] of REVIEWED_MANAGED_MEMORY_SOURCES) {
    const source = projected.source_bindings.find((source) => source.source_id === id);
    if (!isDeepStrictEqual(source, { source_id: id, path, selector, sha256: after })) return null;
    source.sha256 = before;
  }
  return isReviewedT13SourceCatalog(projected) ? projected : null;
}
export function isReviewedA08SourceCatalog(catalog) {
  return catalog != null && createHash("sha256").update(JSON.stringify(canonicalCatalog(catalog))).digest("hex") === REVIEWED_A08_SOURCE_CATALOG_SHA256;
}
export function reviewedA08DeclarationDeltaMatches(previous, target) {
  if (!isReviewedA08SourceCatalog(previous) || !Array.isArray(target?.source_bindings) || !Array.isArray(target.owners)) return false;
  const reduced = structuredClone(target), added = new Map(REVIEWED_ADDED_BINDINGS.map((row) => [row[0], row]));
  const additions = reduced.source_bindings.filter((binding) => added.has(binding.source_id));
  if (additions.length !== added.size || REVIEWED_ADDED_BINDINGS.some(([id, path, selector]) => additions.filter((binding) =>
    exactKeys(binding, ["source_id", "path", "selector", "sha256"]) && binding.source_id === id && binding.path === path
      && binding.selector === selector && HEX.test(binding.sha256)).length !== 1)) return false;
  reduced.source_bindings = reduced.source_bindings.filter((binding) => !added.has(binding.source_id));
  if (reduced.source_bindings.length !== previous.source_bindings.length) return false;
  for (let index = 0; index < reduced.source_bindings.length; index++) {
    const binding = reduced.source_bindings[index], old = previous.source_bindings[index];
    const footprint = ({ sha256: _sha, ...fields }) => fields;
    if (!isDeepStrictEqual(footprint(binding), footprint(old)) || !HEX.test(binding.sha256)) return false;
    binding.sha256 = old.sha256;
  }
  const multimedia = reduced.owners.filter((owner) => owner.owner === "beichen.multimedia");
  if (multimedia.length !== 1 || !isDeepStrictEqual(multimedia[0], REVIEWED_MULTIMEDIA_OWNER)) return false;
  reduced.owners = reduced.owners.filter((owner) => owner.owner !== "beichen.multimedia");
  const chart = reduced.owners.find((owner) => owner.owner === "beichen.data_chart")?.leaves?.find((leaf) => leaf.leaf_id === "source-files");
  if (chart?.root_binding?.paths?.filter((path) => path === REVIEWED_CHART_SOURCE_PATH).length !== 1) return false;
  chart.root_binding.paths = chart.root_binding.paths.filter((path) => path !== REVIEWED_CHART_SOURCE_PATH);
  return isDeepStrictEqual(reduced, previous);
}

function validDeferredMemeEvidence(inspection, expected) {
  const evidence = inspection?.deferred_empty_meme_initialization;
  if (expected.baselineBuildId !== A07_BUILD_ID || expected.baselineManifestSha256 !== A07_MANIFEST_SHA256
    || inspection?.schema_version !== 1 || inspection.read_only !== true || inspection.supported !== true
    || !Array.isArray(inspection.block_reasons) || inspection.block_reasons.length !== 0
    || !exactKeys(evidence, ["schema_version", "scope", "source_build_id", "source_schema_version", "target_schema_version", "identity_catalog", "libraries", "supported", "block_reasons"])
    || evidence.schema_version !== 1 || evidence.scope !== DEFERRED_MEME_SCOPE || evidence.source_build_id !== A07_BUILD_ID
    || evidence.source_schema_version !== 0 || evidence.target_schema_version !== 1 || evidence.supported !== true
    || !Array.isArray(evidence.block_reasons) || evidence.block_reasons.length !== 0
    || !exactKeys(evidence.identity_catalog, ["path", "size_bytes", "sha256"])
    || evidence.identity_catalog.path !== "identities/catalog.json" || !HEX.test(evidence.identity_catalog.sha256)
    || !Number.isSafeInteger(evidence.identity_catalog.size_bytes) || evidence.identity_catalog.size_bytes <= 0
    || evidence.identity_catalog.size_bytes > 1024 * 1024 || !Array.isArray(evidence.libraries) || evidence.libraries.length > 1024) return false;
  const people = new Set();
  let last = null;
  return evidence.libraries.every((library) => {
    const person = library?.person_id;
    if (typeof person !== "string" || !/^[A-Za-z0-9._-]{1,128}$/.test(person) || [".", ".."].includes(person)
      || people.has(person.toLowerCase()) || last !== null && last >= person
      || library.path !== `sidecars/beichen/${person}/meme_library/catalog.sqlite3`) return false;
    people.add(person.toLowerCase()); last = person;
    if (library.status === "absent") return exactKeys(library, ["person_id", "path", "status"]);
    return exactKeys(library, ["person_id", "path", "status", "schema_version", "item_count", "item_tag_count", "size_bytes", "sha256"])
      && library.status === "empty_unversioned" && library.schema_version === 0 && library.item_count === 0 && library.item_tag_count === 0
      && Number.isSafeInteger(library.size_bytes) && library.size_bytes >= 100 && library.size_bytes <= 64 * 1024 * 1024 && HEX.test(library.sha256);
  });
}

export function validateProgramOnlyValidation(journal, expected) {
  const validation = journal?.program_only_validation;
  need(exactKeys(validation, ["scope", "data_snapshot_unchanged", "owner_contracts_unchanged", "authenticated_owner_readback_performed"])
    && validation.data_snapshot_unchanged === true && validation.authenticated_owner_readback_performed === false,
  "internal_update.journal_commit_mismatch");
  if (validation.scope === "whole_release_program_only_no_data_migration" && validation.owner_contracts_unchanged === true) {
    need(expected.ownerCatalogTransition == null || expected.ownerCatalogTransition === "same_contract", "internal_update.journal_commit_mismatch");
    return "same_contract";
  }
  if (validation.scope === REVIEWED_A08_PROGRAM_SCOPE) {
    const inspection = journal.read_only_inspection;
    need(validation.owner_contracts_unchanged === false && expected.ownerCatalogTransition === REVIEWED_A08_CATALOG_SCOPE
      && expected.baselineBuildId === A08_BUILD_ID && expected.baselineManifestSha256 === A08_MANIFEST_SHA256
      && inspection?.schema_version === 1 && inspection.read_only === true && inspection.supported === true
      && Array.isArray(inspection.block_reasons) && inspection.block_reasons.length === 0, "internal_update.reviewed_a08_catalog_evidence_invalid");
    return REVIEWED_A08_CATALOG_SCOPE;
  }
  if (validation.scope === REVIEWED_MANAGED_PROGRAM_SCOPE) {
    const inspection = journal.read_only_inspection;
    need(validation.owner_contracts_unchanged === false && expected.ownerCatalogTransition === REVIEWED_MANAGED_CATALOG_SCOPE
      && isReviewedManagedSourceIdentity(expected.baselineBuildId, expected.baselineManifestSha256)
      && inspection?.schema_version === 1 && inspection.read_only === true && inspection.supported === true
      && Array.isArray(inspection.block_reasons) && inspection.block_reasons.length === 0,
    "internal_update.reviewed_managed_catalog_evidence_invalid");
    return REVIEWED_MANAGED_CATALOG_SCOPE;
  }
  if (validation.scope === A09_PROGRAM_SCOPE) {
    const inspection = journal.read_only_inspection;
    need(validation.owner_contracts_unchanged === false && expected.ownerCatalogTransition === A09_CATALOG_SCOPE
      && a09Handoff(expected) && journal.schema_version === 3
      && inspection?.schema_version === 1 && inspection.read_only === true && inspection.supported === true
      && Array.isArray(inspection.block_reasons) && inspection.block_reasons.length === 0,
    "internal_update.reviewed_a09_short_slot_evidence_invalid");
    return A09_CATALOG_SCOPE;
  }
  need(validation.scope === DEFERRED_MEME_PROGRAM_SCOPE && validation.owner_contracts_unchanged === false
    && expected.ownerCatalogTransition === DEFERRED_MEME_SCOPE
    && validDeferredMemeEvidence(journal.read_only_inspection, expected), "internal_update.deferred_empty_meme_evidence_invalid");
  return DEFERRED_MEME_SCOPE;
}

function unadmittedToolLocalState(path) {
  const parts = path.toLowerCase().split("/").map((part) => part.replace(/[ .]+$/u, ""));
  return parts.some((part, index) => part === "vision_control" && parts[index + 1] === ".runtime");
}

export function validateInstallerReceipt(receipt, paths, expected, length) {
  need(receipt?.schema_version === 2 && receipt.status === "compiled_not_runtime_accepted"
    && receipt.package_profile === "internal" && receipt.release_channel === "internal"
    && receipt.release_role === (expected.releaseRole ?? "upgrade_probe")
    && receipt.fresh_only === false && receipt.build_id === expected.buildId && samePath(receipt.source_root, paths.candidate)
    && samePath(receipt.output, paths.installer) && receipt.sha256 === expected.installerSha256 && receipt.length === length
    && receipt.update_existing_flat_default_installation === true && receipt.update_unmapped_external_data === false
    && receipt.update_existing_managed_installation === true && receipt.update_data_root_input === false
    && receipt.update_os_privilege_elevation === false && receipt.update_automatic_process_termination === false
    && receipt.automatic_application_start?.update_after_commit === true, "internal_update.installer_binding_invalid");
  if (Object.hasOwn(receipt, "installer_diagnostic_schema_version"))
    need(Number.isInteger(receipt.installer_diagnostic_schema_version) && receipt.installer_diagnostic_schema_version === 1,
      "internal_update.installer_diagnostic_capability_invalid");
}

export function validateOwnerReadbackResult(value, phase) {
  need(["before_upgrade", "after_upgrade"].includes(phase) && value?.kind === "internal_release_owner_readback"
    && value.schema_version === 1 && value.phase === phase && value.status === "passed" && value.auth_mode === "normal"
    && (phase === "before_upgrade" ? value.same_data_root_required === true : value.same_person_device_and_data_root === true),
  "internal_update.owner_readback_incomplete");
  return value;
}

export function validatePreview(plan, paths, expected) {
  const sourceActivation = expected.sourceActivation ?? null;
  need(plan?.schema_version === 1 && plan.ready === true && plan.scope === "whole_release_program_only"
    && plan.installation_layout === (sourceActivation ? "managed_activation" : "flat_default_data")
    && isDeepStrictEqual(plan.activation, sourceActivation)
    && samePath(plan.installation_root, paths.installation) && samePath(plan.resource_root, expected.sourceProgramRoot ?? paths.installation)
    && samePath(plan.data_root, paths.data) && samePath(plan.backup_root, paths.backup)
    && plan.current_build_id === expected.baselineBuildId && plan.candidate_build_id === expected.buildId
    && typeof plan.candidate_root === "string" && isAbsolute(plan.candidate_root), "internal_update.preview_scope_mismatch");
  return plan;
}

export function validateAttempt(locator, paths, expected) {
  need(locator?.schema_version === 1 && locator.outcome === "uncertain" && locator.phase === null
    && HEX.test(locator.session_id ?? "") && locator.current_build_id === expected.baselineBuildId && locator.candidate_build_id === expected.buildId,
  "internal_update.attempt_binding_invalid");
  const journal = resolve(paths.backup, `yichen-upgrade-${locator.session_id}`, "maintenance-journal.json");
  need(samePath(locator.journal_path, journal), "internal_update.journal_outside_owned_attempt");
  return journal;
}

export function validateCommit(completion, journal, descriptor, plan, locator, paths, expected) {
  need(completion?.schema_version === 1 && completion.outcome === "committed" && completion.phase === "activated_without_data_migration"
    && completion.current_build_id === expected.baselineBuildId && completion.candidate_build_id === expected.buildId
    && completion.active_build_id === expected.buildId && completion.session_id === locator.session_id
    && samePath(completion.journal_path, locator.journal_path) && completion.error === null && completion.error_code === null
    && completion.application_started === true && completion.authenticated_owner_readback_performed === false,
  "internal_update.commit_result_mismatch");
  const protocol = startupProtocol(expected);
  need(journal?.schema_version === (protocol === 2 ? 3 : 2) && journal.phase === completion.phase && journal.error_code === null
    && HEX.test(journal.inventory_sha256 ?? "") && journal.owner_validation === null, "internal_update.journal_commit_mismatch");
  validateProgramOnlyValidation(journal, expected);
  const request = journal.request;
  need(request?.session_id === locator.session_id && request.expected_build_id === expected.buildId
    && samePath(request.installation_root, paths.installation) && samePath(request.program_root, expected.sourceProgramRoot ?? paths.installation)
    && samePath(request.data_root, paths.data) && samePath(request.backup_root, paths.backup)
    && samePath(request.candidate_root, plan.candidate_root), "internal_update.journal_scope_mismatch");
  const previous = journal.activation?.previous;
  const candidate = journal.activation?.candidate;
  if (protocol === 2) return validateShortDescriptors(journal, descriptor, locator, paths, expected);
  for (const item of [previous, candidate]) need(item?.schema_version === 1 && item.base_build_id === (expected.installationBaseBuildId ?? expected.baselineBuildId)
    && samePath(item.installation_root, paths.installation) && samePath(item.data_root, paths.data), "internal_update.descriptor_scope_mismatch");
  if (expected.managedSource || expected.a09LineageStep === "a09") {
    if (expected.a09LineageStep === "a09") lineageStep(expected);
    need(expected.sourceActivation?.active_build_id === expected.baselineBuildId
      && isDeepStrictEqual(previous, expected.sourceActivation) && previous.previous_build_id === null
      && candidate.active_build_id === expected.buildId && candidate.previous_build_id === expected.baselineBuildId
      && candidate.session_id === locator.session_id && isDeepStrictEqual(descriptor, candidate),
    "internal_update.managed_descriptor_mismatch");
    return;
  }
  need(previous.active_build_id === null && previous.previous_build_id === null
    && candidate.active_build_id === expected.buildId && candidate.previous_build_id === null
    && (expected.sourceActivation ? isDeepStrictEqual(previous, expected.sourceActivation) : previous.session_id === locator.session_id)
    && candidate.session_id === locator.session_id
    && isDeepStrictEqual(descriptor, candidate), "internal_update.first_adoption_descriptor_mismatch");
}

function validateShortDescriptors(journal, descriptor, locator, paths, expected) {
  const previous = journal.activation?.previous, candidate = journal.activation?.candidate;
  const migration = a09Handoff(expected);
  const base = expected.installationBaseBuildId ?? expected.baselineBuildId;
  need(!expected.managedSource && (expected.ownerCatalogTransition === (migration ? A09_CATALOG_SCOPE : "same_contract")),
    "internal_update.short_scope_not_admitted");
  for (const item of [previous, candidate]) need(exactKeys(item, DESCRIPTOR_KEYS)
    && item.base_build_id === base && item.base_build_id.length === 64 && HEX.test(item.base_build_id)
    && samePath(item.installation_root, paths.installation) && samePath(item.data_root, paths.data)
    && typeof item.session_id === "string" && item.session_id.length === 64 && HEX.test(item.session_id),
  "internal_update.descriptor_scope_mismatch");
  need(previous.schema_version === (migration ? 1 : 2) && candidate.schema_version === 2
    && (previous.active_build_id === null || previous.active_build_id === expected.baselineBuildId)
    && (previous.active_build_id !== null || base === expected.baselineBuildId)
    && (previous.previous_build_id === null || previous.active_build_id !== null
      && typeof previous.previous_build_id === "string" && previous.previous_build_id.length === 64 && HEX.test(previous.previous_build_id)
      && previous.previous_build_id !== previous.active_build_id)
    && (expected.sourceActivation ? isDeepStrictEqual(previous, expected.sourceActivation)
      : previous.active_build_id === null && previous.previous_build_id === null && previous.session_id === locator.session_id)
    && candidate.active_build_id === expected.buildId && candidate.previous_build_id === previous.active_build_id
    && candidate.session_id === locator.session_id && isDeepStrictEqual(descriptor, candidate),
  "internal_update.short_descriptor_mismatch");
  const priorRoot = previous.active_build_id === null ? paths.installation : releaseSlot(paths.installation, previous.active_build_id, previous.schema_version);
  need(samePath(priorRoot, expected.sourceProgramRoot ?? paths.installation), "internal_update.short_previous_slot_mismatch");
  if (migration) {
    const expectedSha = expected.sourceDescriptorSha256 ?? null;
    const proof = journal.root_handoff;
    need((previous.active_build_id === null ? base === A09_BUILD_ID && !expected.a09History
      : base === A07_BUILD_ID && (expected.a09History ? previous.previous_build_id === A08_BUILD_ID
        : [null, A08_BUILD_ID].includes(previous.previous_build_id)))
      && (expected.sourceActivation ? typeof expectedSha === "string" && expectedSha.length === 64 && HEX.test(expectedSha) : expectedSha === null)
      && exactKeys(proof, ["descriptor_sha256", "launcher_dacl"]) && proof.descriptor_sha256 === expectedSha
      && Array.isArray(proof.launcher_dacl) && proof.launcher_dacl.length === 32
      && proof.launcher_dacl.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255),
    "internal_update.short_handoff_proof_invalid");
  } else {
    need(!Object.hasOwn(journal, "root_handoff"), "internal_update.short_handoff_proof_invalid");
  }
  return releaseSlot(paths.installation, candidate.active_build_id, 2);
}

async function boundManifest(root, digest, counters) {
  const path = resolve(root, MANIFEST);
  const info = await ordinary(path, "file", counters);
  need(info.size > 0 && info.size <= 32 * 1024 * 1024, "internal_update.manifest_binding_changed");
  const bytes = await readFile(path);
  counters.byte_sha256_calls++;
  need(bytes.length === info.size && hashBytes(bytes) === digest, "internal_update.manifest_binding_changed");
  return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
}

export async function readShortSelection(paths, session, resource, descriptor, journal, expected, report) {
  const counters = report.counters;
  need(descriptor?.schema_version === 2 && descriptor.active_build_id === expected.buildId
    && samePath(resource, releaseSlot(paths.installation, expected.buildId, 2)), "internal_update.release_slot_binding_invalid");
  await ordinaryChain(paths.installation, resource, counters);
  const active = await boundManifest(resource, expected.manifestSha256, counters);
  need(active.build_id === descriptor.active_build_id && active.activation?.startup_protocol === 2,
    "internal_update.short_selected_manifest_mismatch");
  const proof = { startup_protocol: 2, resource_root: resource, selected_manifest_sha256: expected.manifestSha256,
    root_handoff: false };
  if (a09Handoff(expected)) {
    const oldRoot = await boundManifest(paths.installation,
      descriptor.base_build_id === A07_BUILD_ID ? A07_MANIFEST_SHA256 : A09_MANIFEST_SHA256, counters);
    need(oldRoot.build_id === descriptor.base_build_id, "internal_update.short_handoff_proof_invalid");
    const saved = resolve(session, "old-root");
    await ordinaryChain(session, saved, counters);
    const verifyMember = async (directory, manifest, name) => {
      const member = manifest.program_files.find((file) => file.path === name);
      const path = resolve(directory, name), info = await ordinary(path, "file", counters);
      need(info.size === member?.size_bytes && await fileHash(path, counters) === member.sha256,
        "internal_update.short_handoff_member_changed");
    };
    await verifyMember(saved, oldRoot, "yichen.exe");
    for (const name of ["yichen.exe", ...SHORT_ROOT_SCRIPTS]) {
      if (active.program_files.some((file) => file.path === name)) await verifyMember(paths.installation, active, name);
      else need(await absent(resolve(paths.installation, name)), "internal_update.short_handoff_member_changed");
    }
    const savedPointer = resolve(saved, "active-release.json");
    const descriptorHash = journal.root_handoff.descriptor_sha256;
    if (descriptorHash === null) need(await absent(savedPointer), "internal_update.short_handoff_proof_invalid");
    else {
      need(isDeepStrictEqual(await jsonFile(savedPointer, counters, 16 * 1024), journal.activation.previous)
        && await fileHash(savedPointer, counters) === descriptorHash, "internal_update.short_handoff_proof_invalid");
      const prior = journal.activation.previous;
      if (prior.active_build_id) await ordinaryChain(paths.installation, releaseSlot(paths.installation, prior.active_build_id, 1), counters);
      if (expected.a09History) {
        for (const [build, sha] of [[A08_BUILD_ID, A08_MANIFEST_SHA256], [A09_BUILD_ID, A09_MANIFEST_SHA256]]) {
          const slot = releaseSlot(paths.installation, build, 1);
          await ordinaryChain(paths.installation, slot, counters);
          const retained = await boundManifest(slot, sha, counters);
          need(retained.build_id === build && retained.activation?.startup_protocol === 1, "internal_update.a09_legacy_slot_changed");
        }
        proof.retained_legacy_build_ids = [A08_BUILD_ID, A09_BUILD_ID];
      }
    }
    proof.root_handoff = true;
    proof.original_root_launcher_and_descriptor_backup_verified = true;
    proof.candidate_root_launcher_and_scripts_verified = true;
  }
  return proof;
}

async function inspectSeal(paths, expected, report, { existingOwner = false, sourceActivation = null, observeCopy = false } = {}) {
  const targetProtocol = startupProtocol(expected), migration = a09Handoff(expected);
  const sourceProtocol = migration ? 1 : targetProtocol;
  const legacyStep = lineageStep(expected);
  if (legacyStep) need(samePath(paths.candidate, resolve(paths.workspace, legacyStep.target.candidate))
    && samePath(paths.installer, resolve(paths.workspace, legacyStep.target.installer)), "internal_update.a09_lineage_artifact_path_invalid");
  const loaded = [];
  for (const [root, buildId, manifestHash, from] of [[expected.sourceProgramRoot ?? paths.installation, expected.baselineBuildId, expected.baselineManifestSha256, null],
    [paths.candidate, expected.buildId, expected.manifestSha256, expected.baselineBuildId]]) {
    await ordinaryChain(paths.workspace, root, report.counters);
    const manifestPath = resolve(root, MANIFEST);
    await ordinary(manifestPath, "file", report.counters);
    const bytes = await readFile(manifestPath);
    report.counters.byte_sha256_calls++;
    need(bytes.length <= 64 * 1024 * 1024 && hashBytes(bytes) === manifestHash, "internal_update.manifest_binding_changed");
    const manifest = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    // The historical target catalogs are admitted only by their exact original seals.
    const entries = validateManifest(manifest, buildId, legacyStep ? null : from, { verifiedManifestSha256: manifestHash,
      managedSourceActivation: expected.managedSource ? sourceActivation : null, protocol: from ? targetProtocol : sourceProtocol,
      legacyA09Source: (!from && migration) || (legacyStep?.target.build === A09_BUILD_ID && from != null) });
    if (from && legacyStep) need(isDeepStrictEqual(manifest.activation.validated_from_build_ids,
      buildId === A08_BUILD_ID ? [A07_BUILD_ID] : [A07_BUILD_ID, A08_BUILD_ID]), "internal_update.a09_lineage_sources_invalid");
    // The settled predecessor retained this selected baseline payload.
    for (const name of existingOwner && root === paths.installation ? [] : ["yichen.exe", HELPER]) {
      await ordinaryChain(root, dirname(resolve(root, name)), report.counters);
      const info = await ordinary(resolve(root, name), "file", report.counters);
      need(info.size === entries.get(name).size_bytes && await fileHash(resolve(root, name), report.counters) === entries.get(name).sha256,
        "internal_update.launch_payload_binding_changed");
    }
    loaded.push(manifest);
  }
  need(isDeepStrictEqual(loaded[0].maintenance.owner_schema_matrix, loaded[1].maintenance.owner_schema_matrix)
    && isDeepStrictEqual(loaded[0].maintenance.sidecar_schema_matrix, loaded[1].maintenance.sidecar_schema_matrix)
    && loaded[0].maintenance.postgres_major_version === loaded[1].maintenance.postgres_major_version
    && loaded[0].maintenance.design_layout_version === loaded[1].maintenance.design_layout_version,
  "internal_update.same_owner_schema_required");
  if (legacyStep) need(isReviewedA08SourceCatalog(loaded[1].maintenance.persistent_owner_catalog)
    && (legacyStep.source.build === A07_BUILD_ID
      ? catalogDigest(loaded[0].maintenance.persistent_owner_catalog) === A07_SOURCE_CATALOG_SHA256
      : isDeepStrictEqual(loaded[0].maintenance.persistent_owner_catalog, loaded[1].maintenance.persistent_owner_catalog)),
  "internal_update.a09_lineage_catalog_invalid");
  const catalogTransition = legacyStep ? legacyStep.source.build === A07_BUILD_ID ? DEFERRED_MEME_SCOPE : "same_contract"
    : classifyOwnerCatalogTransition(loaded[0].maintenance.persistent_owner_catalog,
    loaded[1].maintenance.persistent_owner_catalog, { sourceBuildId: expected.baselineBuildId,
      sourceManifestSha256: expected.baselineManifestSha256, sourceProtocol, targetProtocol });
  for (const [root, names] of [[paths.installation, [...(existingOwner ? [] : ["data"]), "active-release.next.json",
    ...(sourceActivation ? (targetProtocol === 2 ? [".r"] : []) : ["active-release.json", "releases", ...(targetProtocol === 2 ? [".r"] : [])]),
    ...(migration ? SHORT_ROOT_SCRIPTS : [])]],
    [paths.candidate, ["data", "LOCAL-TEST.txt"]]])
    for (const name of names) need(await absent(resolve(root, name)), "internal_update.baseline_or_candidate_not_fresh");
  const installer = await ordinary(paths.installer, "file", report.counters);
  need(await fileHash(paths.installer, report.counters) === expected.installerSha256, "internal_update.installer_hash_changed");
  if (expected.releaseRole) need(loaded[1].release_role === expected.releaseRole, "internal_update.candidate_role_mismatch");
  const installerReceipt = await jsonFile(`${paths.installer}.json`, report.counters);
  validateInstallerReceipt(installerReceipt, paths, { ...expected, releaseRole: loaded[1].release_role }, installer.size);
  report.installer_declaration = { receipt_path: `${paths.installer}.json`, length: installer.size,
    ...(Object.hasOwn(installerReceipt, "installer_diagnostic_schema_version") ? { installer_diagnostic_schema_version: 1 } : {}),
    cpu_data_companion: installerReceipt.cpu_data_companion == null ? null : {
      file_suffix: installerReceipt.cpu_data_companion.file_suffix === ".cpu-data.zip" ? ".cpu-data.zip" : null,
      length: Number.isSafeInteger(installerReceipt.cpu_data_companion.length) && installerReceipt.cpu_data_companion.length > 0
        ? installerReceipt.cpu_data_companion.length : null,
      sha256: HEX.test(installerReceipt.cpu_data_companion.sha256 ?? "") ? installerReceipt.cpu_data_companion.sha256 : null } };
  if (legacyStep) {
    const companion = await ordinary(`${paths.installer}.cpu-data.zip`, "file", report.counters);
    // Original NSIS independently verifies the companion digest during extraction.
    need(installer.size === legacyStep.target.length && companion.size === LEGACY_COMPANION.length
      && installerReceipt.cpu_data_companion?.build_id === expected.buildId
      && isDeepStrictEqual(report.installer_declaration.cpu_data_companion, LEGACY_COMPANION),
    "internal_update.a09_lineage_companion_invalid");
  }
  report.seals = { baseline_build: expected.baselineBuildId, baseline_manifest_sha256: expected.baselineManifestSha256, candidate_build: expected.buildId,
    candidate_manifest_sha256: expected.manifestSha256, installer_sha256: expected.installerSha256,
    scope: existingOwner
      ? "Exact manifests and new launch/helper/installer bytes; selected baseline payload reused from the settled predecessor. Original transaction verifies full trees."
      : "Exact manifests and launch/helper/installer bytes. Prior Root full inventories are reused; original transaction verifies full trees." };
  report.code_payload_changed = validateProbeProgramPair(loaded[0], loaded[1]);
  report.baseline_application_version = loaded[0].version;
  report.probe_application_version = loaded[1].version;
  report.application_version_transition_validated = loaded[0].version !== loaded[1].version;
  report.release_role = loaded[1].release_role;
  report.persistent_catalog = { schema_version: 1, source_target_equal: catalogTransition === "same_contract", transition_scope: catalogTransition,
    owner_count: loaded[0].maintenance.persistent_owner_catalog.owners.length,
    leaf_count: loaded[0].maintenance.persistent_owner_catalog.owners.reduce((count, owner) => count + owner.leaves.length, 0),
    authenticated_catalog_coverage_proven: false,
    scope: catalogTransition === "same_contract"
      ? "Declaration equality only. Per-hook owner results, inactive routes and external dependency gaps remain separate runtime evidence."
      : catalogTransition === REVIEWED_MANAGED_CATALOG_SCOPE
        ? "Only the exact reviewed A08/t13 source and this build's fixed external maintenance declarations plus two memory-only startup source changes are admitted. Old Data codecs and paths remain unchanged; sibling environments, pending downloads and unknown refresh responsibility are preserved outside Data backup. This is not actual external dependency installation, OS-token backup or authenticated owner readback evidence."
      : catalogTransition === REVIEWED_A08_CATALOG_SCOPE
        ? "Only the exact sealed A08 source catalog to this build's trusted multimedia/cache and chart-source declaration extension is admitted. No Data migration or byte equality of catalog declarations is claimed; unchanged Data/metadata, cold/backup/rollback and authenticated owner readback remain independently required. This round-specific exception is not a new-install or future-source restriction."
      : catalogTransition === A09_CATALOG_SCOPE
        ? "Only the exact a09 seal and reviewed target declaration are admitted. The cold handoff changes program entrypoints and the active slot, not Data or credentials. This is not authenticated readback or proof of a different legacy installation."
        : "Only exact a07 to bundled meme schema 1, its pinned release-version-only Tauri projection, and three reviewed approval/directory-policy source pin pairs are admitted, conditional on the helper's bound empty-library inspection and independent backup proof. Normal owner initialization on first library access performs the deferred change; process launch alone does not prove it, and downgrade is not promised." };
  return observeCopy ? copyObservationExpectation(loaded[1].program_files) : null;
}

export async function verifyBackup(session, inventory, report) {
  for (const [label, files, directories] of [["old-program", inventory.program, inventory.program_directories],
    ["old-data", inventory.data, inventory.data_directories]]) {
    need(Array.isArray(files) && files.length <= 250_000 && Array.isArray(directories) && directories.length <= 250_000,
      "internal_update.backup_inventory_invalid");
    const root = resolve(session, label);
    const actual = new Map();
    const actualDirectories = new Set();
    const pending = [root];
    while (pending.length) {
      const directory = pending.pop();
      await ordinary(directory, "directory", report.counters);
      for (const entry of await readdir(directory, { withFileTypes: true })) {
        const path = resolve(directory, entry.name);
        need(inside(root, path) && !entry.isSymbolicLink(), "internal_update.backup_path_escaped");
        const name = relative(root, path).split(sep).join("/");
        if (entry.isDirectory()) { actualDirectories.add(name); pending.push(path); }
        else actual.set(name, path);
      }
      need(actual.size <= 250_000 && actualDirectories.size <= 250_000, "internal_update.backup_inventory_over_budget");
    }
    need(actual.size === files.length && actualDirectories.size === directories.length, "internal_update.backup_inventory_changed");
    const seen = new Set();
    for (const row of files) {
      need(validMember(row?.path) && HEX.test(row.sha256 ?? "") && Number.isSafeInteger(row.size_bytes) && row.size_bytes >= 0
        && !seen.has(row.path.toLowerCase()) && actual.has(row.path), "internal_update.backup_member_invalid");
      seen.add(row.path.toLowerCase());
      const info = await ordinary(actual.get(row.path), "file", report.counters);
      need(info.size === row.size_bytes && await fileHash(actual.get(row.path), report.counters) === row.sha256,
        "internal_update.backup_file_changed");
    }
    need(new Set(directories).size === directories.length && directories.every((name) => validMember(name) && actualDirectories.has(name)),
      "internal_update.backup_directories_changed");
    report.backup_readback ??= {};
    report.backup_readback[label] = { files: files.length, directories: directories.length, hash_passes_per_file: 1 };
  }
}

export function safeFailure(error) {
  if (/^internal_update\.[a-z0-9_]+$/.test(error?.gateCode ?? "")) {
    const failure = { code: error.gateCode }, result = error.originalInstallerResult;
    if (error.gateCode === "internal_update.installer_not_plain_committed" && result?.source === "original_installer_result_file"
      && INSTALLER_OUTCOMES.has(result.outcome) && result.outcome !== "committed") {
      failure.source = result.source;
      failure.installer_outcome = result.outcome;
      failure.installer_phase = typeof result.phase === "string" && /^[a-z][a-z_]{0,63}$/.test(result.phase) ? result.phase : null;
      failure.installer_error_code = typeof result.error_code === "string" && INSTALLER_ERROR_CODE.test(result.error_code) ? result.error_code : null;
    }
    return failure;
  }
  if (/^owner_readback\.[a-z_]+$/.test(error?.message ?? ""))
    return { code: "internal_update.owner_hook_failed", owner_code: error.message };
  const native = /^([a-z][a-z0-9_.]+): ([a-z][a-z0-9_.]+)$/.exec(error?.message ?? "");
  return native ? { code: "internal_update.native_command_failed", command: native[1], native_code: native[2], semantic: error.semantic === true }
    : { code: "internal_update.unclassified_failure" };
}

export async function waitBounded(action, milliseconds) {
  let timer;
  try { return await Promise.race([action, new Promise((_, reject) => {
    timer = setTimeout(() => reject(Object.assign(new Error("internal_update.observation_unknown"), { gateCode: "internal_update.observation_unknown" })), milliseconds);
  })]); }
  finally { clearTimeout(timer); }
}

export function withoutExternalBeichenRuntime(environment) {
  const child = { ...environment };
  for (const key of Object.keys(child)) if (key.toUpperCase() === "YICHEN_BEICHEN_RUNTIME_ROOT") delete child[key];
  return child;
}

function bindSessionOperations(context) {
  context.call = async (name, command, payload, options) => {
    const before = performance.now();
    context.report.counters.native_calls++;
    try { return await context.native.invoke(context.peer, name, command, payload, options); }
    finally { const row = context.report.commands.at(-1); if (row) row.duration_ms = Math.round(performance.now() - before); }
  };
  context.check = async (name, work) => {
    const before = performance.now();
    const row = { name, status: "unknown" }; context.report.checks.push(row);
    try { const value = await work(); row.status = "passed"; return value; }
    catch (error) { row.failure = safeFailure(error); throw error; }
    finally { row.duration_ms = Math.round(performance.now() - before); }
  };
  context.environment = (profile, port) => {
    const env = withoutExternalBeichenRuntime(context.native.nativeEnvironment(context.paths.data, profile, port));
    delete env.YICHEN_DATA_ROOT;
    if (context.temporaryRoot) { env.TEMP = context.temporaryRoot; env.TMP = context.temporaryRoot; }
    return env;
  };
  context.persistProgress = () => writeFile(resolve(context.paths.root, "session-progress.json"), JSON.stringify(context.report, null, 2));
}

async function pinnedManagedJson(workspace, reference, counters) {
  need(exactKeys(reference, ["path", "sha256"]) && HEX.test(reference.sha256 ?? ""), "internal_update.managed_evidence_pin_required");
  return readManagedEvidence(workspace, reference.path, counters, reference.sha256);
}

async function readManagedEvidence(workspace, file, counters, sha256 = null) {
  const path = resolve(workspace, file);
  need(inside(resolve(workspace, ".validation"), path), "internal_update.managed_evidence_outside_scope");
  await ordinaryChain(resolve(workspace), dirname(path), counters);
  const before = await ordinary(path, "file", counters);
  need(before.size > 0 && before.size <= 128 * 1024 * 1024, "internal_update.json_size_invalid");
  const bytes = await readFile(path), after = await lstat(path);
  counters.byte_sha256_calls++;
  const digest = hashBytes(bytes);
  need(bytes.length === before.size && before.size === after.size && before.ino === after.ino && before.mtimeMs === after.mtimeMs
    && (sha256 === null || digest === sha256), "internal_update.managed_evidence_changed");
  return { reference: { path, sha256: digest }, bytes, value: JSON.parse(bytes.toString("utf8").replace(/^\uFEFF/, "")) };
}

const a09Counters = () => ({ path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0, file_sha256_calls: 0, byte_sha256_calls: 0 });
const validPid = (pid) => Number.isSafeInteger(pid) && pid > 0;
const completeLineageOwner = (owner) => exactKeys(owner, ["person_id", "device_id", "workspace_id", "account_name_sha256"])
  && HEX.test(owner.person_id) && /^[a-f0-9]{32}$/.test(owner.device_id) && /^[a-f0-9]{32}$/.test(owner.workspace_id)
  && HEX.test(owner.account_name_sha256);
const publicLineageOwner = (auth, account) => ({ person_id: auth?.person_id, device_id: auth?.device_id,
  workspace_id: auth?.personal_workspace_id, account_name_sha256: hashBytes(Buffer.from(account)) });
const ownedLineageProcess = (observed, executable) => validPid(observed?.pid) && samePath(observed.executable, executable)
  && typeof observed.creation_ticks_utc === "string" && /^[1-9][0-9]{0,19}$/.test(observed.creation_ticks_utc);
const normalExitAcknowledged = (value) => isDeepStrictEqual(value, { kind: "acknowledged", accepted: true });

export function validateA09LineageFresh(fresh, paths) {
  const base = A09_LINEAGE[0];
  need(samePath(paths.freshReceipt, resolve(paths.fixtureRoot, "receipt.json"))
    && samePath(paths.fixtureRoot, resolve(dirname(paths.fixtureRoot), "fresh"))
    && inside(resolve(paths.workspace, ".validation"), dirname(paths.fixtureRoot))
    && fresh?.schema_version === 1 && fresh.kind === "internal_release_fresh_acceptance" && fresh.status === "passed"
    && fresh.build_id === base.build && fresh.manifest_sha256 === base.manifest && fresh.installer_sha256 === base.installerSha
    && samePath(fresh.candidate, resolve(paths.workspace, base.candidate)) && samePath(fresh.installer, resolve(paths.workspace, base.installer))
    && samePath(fresh.installed_program, paths.installation) && fresh.release_role === "update" && fresh.temporary_root === null
    && fresh.application_starts === 0 && fresh.automatic_retries === 0 && fresh.old_data_inherited === false
    && fresh.cpu_data_companion == null && Array.isArray(fresh.steps) && fresh.steps.length === 3
    && ["fresh-install", "existing-target-refusal", "installed-inventory"].every((name, i) => {
      const row = fresh.steps[i];
      return row?.name === name && validPid(row.pid) && row.natural_exit_code === (i === 1 ? 2 : 0)
        && Number.isFinite(Date.parse(row.started_at_utc)) && Date.parse(row.exited_at_utc) >= Date.parse(row.started_at_utc)
        && (i === 0 || Date.parse(row.started_at_utc) >= Date.parse(fresh.steps[i - 1].exited_at_utc));
    }), "internal_update.a09_lineage_fresh_invalid");
}

async function bindA09FreshEvidence(paths, fresh, counters) {
  validateA09LineageFresh(fresh.value, paths);
  for (const step of fresh.value.steps) {
    const start = await jsonFile(resolve(paths.fixtureRoot, `${step.name}.started.json`), counters, 16 * 1024);
    const exit = await jsonFile(resolve(paths.fixtureRoot, `${step.name}.exit.json`), counters, 16 * 1024);
    need(isDeepStrictEqual(start, { pid: step.pid, started_at_utc: step.started_at_utc })
      && isDeepStrictEqual(exit, step), "internal_update.a09_lineage_fresh_output_changed");
  }
  return fresh.reference;
}

function a09StepPaths(paths, target) {
  const root = resolve(dirname(paths.fixtureRoot), target.label), backup = resolve(root, "backup");
  return { ...paths, root, backup, candidate: resolve(paths.workspace, target.candidate), installer: resolve(paths.workspace, target.installer),
    receipt: resolve(backup, "installer-preview.json"), started: resolve(backup, "installer-result.started.json"),
    result: resolve(backup, "installer-result.json") };
}

function a09StepEvidencePaths(paths, journal) {
  return { receipt: resolve(paths.root, "receipt.json"), preview: paths.receipt, attempt: paths.started, result: paths.result, journal,
    descriptor: resolve(paths.root, "selected-active-release.json"), launch: resolve(paths.root, `${UPDATE_LAUNCH_LABEL}.launch.json`),
    exit: resolve(paths.root, `${UPDATE_LAUNCH_LABEL}.process-exit.json`), output: resolve(paths.root, `${UPDATE_LAUNCH_LABEL}.output-completion.json`),
    probeReady: resolve(paths.root, "updated-a02.watch-ready.json"), probeExit: resolve(paths.root, "updated-a02.watch-result.json") };
}

function validateA09Output(value, pid) {
  requireOutputCompletion(value);
  need(value.schema_version === 1 && value.kind === "owned_child_completion" && value.pid === pid
    && value.spawn_error === null && value.child_error === null && value.first_failure === null
    && ["stdout", "stderr"].every((lane) => value[lane]?.readable_present === true && value[lane].readable_end === true
      && value[lane].readable_close === true && value[lane].writer_present === true && value[lane].writer_finish === true
      && value[lane].writer_close === true && value[lane].readable_error === null && value[lane].writer_error === null),
  "internal_update.a09_lineage_owned_output_invalid");
}

export function validateA09LineageStep(evidence, paths, freshReference, prior = null) {
  const first = prior === null, source = A09_LINEAGE[first ? 0 : 1], target = A09_LINEAGE[first ? 1 : 2];
  const { receipt, preview, attempt, result, journal, descriptor, launch, exit, output, probeReady, probeExit } = evidence;
  const expected = { a09LineageStep: target.label, baselineBuildId: source.build, baselineManifestSha256: source.manifest,
    buildId: target.build, manifestSha256: target.manifest, installerSha256: target.installerSha,
    ownerCatalogTransition: first ? DEFERRED_MEME_SCOPE : "same_contract",
    ...(!first ? { sourceActivation: prior.descriptor, installationBaseBuildId: A07_BUILD_ID,
      sourceProgramRoot: releaseSlot(paths.installation, A08_BUILD_ID, 1) } : {}) };
  const sourceExe = resolve(expected.sourceProgramRoot ?? paths.installation, "yichen.exe");
  const targetRoot = releaseSlot(paths.installation, target.build, 1), native = receipt?.native_readback;
  const owner = receipt?.lineage_identity;
  need(receipt?.schema_version === 1 && receipt.kind === A09_LINEAGE_KIND && receipt.lineage_step === target.label
    && receipt.status === "passed" && receipt.release_role === "update" && receipt.counters?.original_update_attempts === 1
    && receipt.counters.business_retries === 0 && receipt.counters.model_calls_issued === 0
    && receipt.counters.identity_creates === (first ? 1 : 0) && completeLineageOwner(owner)
    && (first || isDeepStrictEqual(owner, prior.owner))
    && isDeepStrictEqual(receipt.input_receipts?.fresh, freshReference)
    && samePath(receipt.installation, paths.installation) && samePath(receipt.data, paths.data)
    && samePath(receipt.backup_root, paths.backup) && samePath(receipt.evidence, paths.root)
    && samePath(receipt.candidate, paths.candidate) && samePath(receipt.input_installer, paths.installer)
    && receipt.seals?.baseline_build === source.build && receipt.seals.baseline_manifest_sha256 === source.manifest
    && receipt.seals.candidate_build === target.build && receipt.seals.candidate_manifest_sha256 === target.manifest
    && receipt.seals.installer_sha256 === target.installerSha && receipt.installer_declaration?.length === target.length
    && isDeepStrictEqual(receipt.installer_declaration.cpu_data_companion, LEGACY_COMPANION)
    && isDeepStrictEqual(receipt.preview, preview) && isDeepStrictEqual(receipt.attempt, attempt) && isDeepStrictEqual(receipt.commit, result)
    && ownedLineageProcess(receipt.baseline_process, sourceExe) && ownedLineageProcess(receipt.updated_process, resolve(targetRoot, "yichen.exe"))
    && (!prior || BigInt(receipt.baseline_process.creation_ticks_utc) > BigInt(prior.targetProcess.creation_ticks_utc))
    && BigInt(receipt.updated_process.creation_ticks_utc) > BigInt(receipt.baseline_process.creation_ticks_utc)
    && native?.build_id === target.build && native.same_person === true && native.same_device === true && native.device_created === false
    && native.personal_workspace_id === owner.workspace_id && samePath(native.program_root, targetRoot) && samePath(native.data_root, paths.data)
    && normalExitAcknowledged(receipt.baseline_exit_acknowledgement) && normalExitAcknowledged(receipt.probe_exit_acknowledgement)
    && isDeepStrictEqual(receipt.baseline_natural_exit, { code: 0, signal: null })
    && receipt.probe_natural_exit?.status === "exited" && receipt.probe_natural_exit.natural_exit_code === 0
    && receipt.probe_natural_exit.timed_out === false && receipt.probe_natural_exit.pid === receipt.updated_process.pid
    && isDeepStrictEqual(probeExit, receipt.probe_natural_exit) && probeReady?.status === "pinned"
    && ownedLineageProcess(probeReady, receipt.updated_process.executable) && probeReady.pid === receipt.updated_process.pid
    && probeReady.creation_ticks_utc === receipt.updated_process.creation_ticks_utc
    && receipt.backup_readback?.["old-program"]?.files > 0 && receipt.backup_readback?.["old-data"]?.files > 0,
  "internal_update.a09_lineage_step_not_settled");
  validateA09Output(receipt.baseline_output_completion, receipt.baseline_process.pid);
  validatePreview(preview, paths, expected);
  validateAttempt(attempt, paths, expected);
  validateCommit(result, journal, descriptor, preview, attempt, paths, expected);
  need(exactKeys(descriptor, DESCRIPTOR_KEYS) && (!prior || descriptor.session_id !== prior.descriptor.session_id)
    && receipt.transaction_proof?.inventory_sha256 === journal.inventory_sha256
    && receipt.transaction_proof.data_snapshot_unchanged === true,
  "internal_update.a09_lineage_transaction_binding_invalid");
  const processes = Array.isArray(receipt.processes) ? receipt.processes : [];
  const installer = processes.filter((process) => samePath(process.executable, paths.installer));
  const files = launch?.files;
  need(launch?.schema_version === 1 && launch.kind === "planned_original_installer_launch"
    && launch.scope === "actual_nsis_update_not_diagnostic_preview" && launch.recorded_before_spawn === true
    && samePath(launch.executable, paths.installer) && samePath(launch.cwd, paths.workspace)
    && launch.expected_candidate_build_id === target.build && launch.declared_installer_sha256 === target.installerSha
    && isDeepStrictEqual(launch.declared_companion, LEGACY_COMPANION)
    && isDeepStrictEqual(launch.args, ["/S", "/UPDATE", `/TARGET=${paths.installation}`, `/BACKUP=${paths.backup}`,
      `/RECEIPT=${paths.receipt}`, `/RESULT=${paths.result}`, "/CONFIRMUPDATE",
      `/DIAGNOSTIC=${resolve(paths.root, `${UPDATE_LAUNCH_LABEL}.installer-diagnostic.ini`)}`])
    && Array.isArray(files) && files.length === 3 && samePath(files[0].path, paths.installer) && files[0].length === target.length
    && samePath(files[1].path, `${paths.installer}.json`) && samePath(files[2].path, `${paths.installer}.cpu-data.zip`)
    && files[2].length === LEGACY_COMPANION.length && installer?.length === 1 && validPid(installer[0].pid)
    && isDeepStrictEqual(installer[0].exit, { code: 0, signal: null })
    && processes.filter((process) => samePath(process.executable, sourceExe)
      && process.pid === receipt.baseline_process.pid && isDeepStrictEqual(process.exit, receipt.baseline_natural_exit)).length === 1,
  "internal_update.a09_lineage_installer_binding_invalid");
  for (const [row, event] of [[exit, "process-exit"], [output, "output-completion"]])
    need(row?.schema_version === 1 && row.kind === "original_installer_process_observation" && row.event === event
      && row.pid === installer[0].pid && samePath(row.executable, paths.installer)
      && row.process_lifecycle_only === true && row.business_verdict_changed === false,
    "internal_update.a09_lineage_installer_observation_invalid");
  need(isDeepStrictEqual(exit.facts, { code: 0, signal: null })
    && isDeepStrictEqual(output.facts, outputCompletionFact(receipt.installer_output_completion)),
  "internal_update.a09_lineage_installer_observation_invalid");
  validateA09Output(output.facts, installer[0].pid);
  return { owner, descriptor, targetProcess: receipt.updated_process };
}

async function loadA09LineageStep(workspace, paths, freshReference, expectedRefs, counters, prior) {
  const read = async (key, path) => {
    if (!expectedRefs) return readManagedEvidence(workspace, path, counters);
    need(samePath(expectedRefs[key]?.path, path), "internal_update.a09_lineage_evidence_path_invalid");
    return pinnedManagedJson(workspace, expectedRefs[key], counters);
  };
  const attempt = await read("attempt", paths.started);
  const target = A09_LINEAGE[prior ? 2 : 1], source = A09_LINEAGE[prior ? 1 : 0];
  const journal = validateAttempt(attempt.value, paths, { baselineBuildId: source.build, buildId: target.build });
  const files = a09StepEvidencePaths(paths, journal);
  if (expectedRefs) need(exactKeys(expectedRefs, Object.keys(files)), "internal_update.a09_lineage_evidence_invalid");
  const loaded = { attempt };
  for (const [key, path] of Object.entries(files)) if (key !== "attempt") loaded[key] = await read(key, path);
  const references = Object.fromEntries(Object.entries(loaded).map(([key, item]) => [key, item.reference]));
  const values = Object.fromEntries(Object.entries(loaded).map(([key, item]) => [key, item.value]));
  need(isDeepStrictEqual(values.receipt.lineage_selected_descriptor, references.descriptor), "internal_update.a09_lineage_evidence_invalid");
  const validated = validateA09LineageStep(values, paths, freshReference, prior);
  const inventory = resolve(dirname(journal), "backup-inventory.json");
  const inventoryInfo = await ordinary(inventory, "file", counters);
  need(inventoryInfo.size > 0 && inventoryInfo.size <= 128 * 1024 * 1024
    && await fileHash(inventory, counters) === values.journal.inventory_sha256, "internal_update.a09_lineage_inventory_changed");
  if (values.receipt.first_commit_observation_hold) {
    const { path, sha256, immutable } = values.receipt.first_commit_observation_hold;
    need(immutable === true && samePath(path, resolve(paths.root, "original-commit-observation-first-hold.json")),
      "internal_update.a09_lineage_evidence_invalid");
    const hold = (await pinnedManagedJson(workspace, { path, sha256 }, counters)).value;
    need(hold.status === "HOLD_failed_or_unknown_no_replay" && hold.failure?.code === "internal_update.observation_unknown"
      && hold.attempt?.session_id === values.attempt.session_id, "internal_update.a09_lineage_evidence_invalid");
  }
  return { ...validated, references };
}

export async function inspectA09ManagedSource(workspace, paths, fresh, historyReference, counters = a09Counters()) {
  const historyPath = resolve(dirname(paths.fixtureRoot), "a09-managed-history.json");
  need(samePath(historyReference?.path, historyPath), "internal_update.a09_lineage_evidence_path_invalid");
  const history = await pinnedManagedJson(workspace, historyReference, counters), value = history.value;
  need(exactKeys(value, ["schema_version", "kind", "status", "fresh", "steps", "owner"])
    && value.schema_version === 1 && value.kind === A09_HISTORY_KIND && value.status === "passed"
    && isDeepStrictEqual(value.fresh, fresh.reference) && Array.isArray(value.steps) && value.steps.length === 2
    && completeLineageOwner(value.owner), "internal_update.a09_lineage_evidence_invalid");
  await bindA09FreshEvidence(paths, fresh, counters);
  const a08 = await loadA09LineageStep(workspace, a09StepPaths(paths, A09_LINEAGE[1]), value.fresh, value.steps[0], counters, null);
  const a09 = await loadA09LineageStep(workspace, a09StepPaths(paths, A09_LINEAGE[2]), value.fresh, value.steps[1], counters, a08);
  need(isDeepStrictEqual(a09.owner, value.owner), "internal_update.a09_lineage_owner_changed");
  const livePointer = await pinnedManagedJson(workspace, { path: resolve(paths.installation, "active-release.json"),
    sha256: a09.references.descriptor.sha256 }, counters);
  need(isDeepStrictEqual(livePointer.value, a09.descriptor) && await absent(resolve(paths.data, PENDING))
    && await absent(resolve(paths.installation, ".r")), "internal_update.a09_lineage_live_selection_changed");
  const slots = resolve(paths.installation, "releases");
  await ordinaryChain(paths.workspace, slots, counters);
  need(isDeepStrictEqual((await readdir(slots)).sort(), [A08_BUILD_ID, A09_BUILD_ID].sort()), "internal_update.a09_legacy_slot_changed");
  for (const seal of A09_LINEAGE) {
    const root = seal.build === A07_BUILD_ID ? paths.installation : releaseSlot(paths.installation, seal.build, 1);
    await ordinaryChain(paths.workspace, root, counters);
    const manifest = await boundManifest(root, seal.manifest, counters);
    need(manifest.build_id === seal.build && manifest.activation?.startup_protocol === 1, "internal_update.a09_legacy_slot_changed");
    if (seal.build === A07_BUILD_ID) {
      const launcher = resolve(root, "yichen.exe"), info = await ordinary(launcher, "file", counters);
      const member = manifest.program_files.find((row) => row.path === "yichen.exe");
      need(info.size === member?.size_bytes && await fileHash(launcher, counters) === member.sha256, "internal_update.a09_legacy_launcher_changed");
    }
  }
  return { reference: history.reference, owner: a09.owner, sourcePointer: livePointer,
    sourceActivation: livePointer.value, sourceProgramRoot: releaseSlot(paths.installation, A09_BUILD_ID, 1),
    installationBaseBuildId: A07_BUILD_ID, sourceDescriptorSha256: livePointer.reference.sha256 };
}

export function validateManagedSourceHistory(history, original, settlement, descriptor, paths, expected) {
  need(original?.kind === "internal_release_same_schema_update" && original.status === "HOLD_failed_or_unknown_no_replay"
    && original.commit?.outcome === "committed" && original.counters?.original_update_attempts === 1
    && expected.baselineBuildId === A08_BUILD_ID && expected.baselineManifestSha256 === A08_MANIFEST_SHA256
    && original.seals?.candidate_build === A08_BUILD_ID && original.seals.candidate_manifest_sha256 === A08_MANIFEST_SHA256
    && original.seals.baseline_build === A07_BUILD_ID && original.seals.baseline_manifest_sha256 === A07_MANIFEST_SHA256
    && samePath(original.installation, paths.installation) && samePath(original.data, paths.data),
  "internal_update.managed_source_not_exact_a08");
  need(history?.kind === "historical_owner_subphases_validated" && history.references?.original && history.references?.supplement
    && history.summary?.original_upgraded_instance_cpu_verified === false
    && settlement?.kind === "internal_release_original_instance_settlement" && settlement.status === "passed"
    && isDeepStrictEqual(settlement.history, history.references) && settlement.natural_exit?.status === "exited"
    && settlement.natural_exit.natural_exit_code === 0 && settlement.natural_exit.timed_out === false
    && isDeepStrictEqual(settlement.exit_acknowledgement, { kind: "acknowledged", accepted: true })
    && isDeepStrictEqual(settlement.original_installer_natural_exit, { code: 0, signal: null }),
  "internal_update.managed_predecessor_not_settled");
  requireOutputCompletion(settlement.installer_output_completion);
  need(exactKeys(descriptor, ["schema_version", "installation_root", "data_root", "base_build_id", "active_build_id", "previous_build_id", "session_id"])
    && descriptor.schema_version === 1 && descriptor.base_build_id === A07_BUILD_ID && descriptor.active_build_id === A08_BUILD_ID
    && descriptor.previous_build_id === null && descriptor.session_id === original.commit.session_id
    && samePath(descriptor.installation_root, paths.installation) && samePath(descriptor.data_root, paths.data),
  "internal_update.managed_source_descriptor_invalid");
  return { sourceProgramRoot: resolve(paths.installation, "releases", A08_BUILD_ID), installationBaseBuildId: A07_BUILD_ID,
    sourceActivation: structuredClone(descriptor) };
}

export async function inspectManagedSource(context, paths, report, { runFile = runParserFile } = {}) {
  const { workspace, expected } = context, references = expected.managedSource;
  need(references && !expected.ownerHooks && /^i:\\/i.test(resolve(workspace)), "internal_update.managed_source_arguments_invalid");
  const original = await pinnedManagedJson(workspace, references.original, report.counters);
  const supplement = await pinnedManagedJson(workspace, references.supplement, report.counters);
  const settlement = await pinnedManagedJson(workspace, references.settlement, report.counters);
  // Reuse the existing read-only joint historical inspection, not new owner seeds.
  const { stdout } = await runFile(process.execPath, [resolve(workspace, "tools/release/finish-internal-release-stages.mjs"),
    "--mode", "history", "--original-receipt", original.reference.path, "--original-sha256", original.reference.sha256,
    "--supplement-receipt", supplement.reference.path, "--supplement-sha256", supplement.reference.sha256],
  { windowsHide: true, timeout: 60_000, maxBuffer: 4 * 1024 * 1024 });
  const history = JSON.parse(stdout);
  need(isDeepStrictEqual(history.references?.original, original.reference)
    && isDeepStrictEqual(history.references?.supplement, supplement.reference), "internal_update.managed_history_binding_invalid");
  const descriptor = await pinnedManagedJson(workspace, history.references.descriptor, report.counters);
  need(samePath(descriptor.reference.path, resolve(paths.installation, "active-release.json"))
    && isDeepStrictEqual(supplement.value.input_evidence?.original_active_descriptor, descriptor.reference),
  "internal_update.managed_source_descriptor_invalid");
  Object.assign(expected, validateManagedSourceHistory(history, original.value, settlement.value, descriptor.value, paths, expected));
  const oldInstaller = original.value.processes.filter((row) => samePath(row.executable, original.value.input_installer));
  need(oldInstaller.length === 1, "internal_update.managed_predecessor_not_settled");
  for (const [event, reference] of Object.entries(settlement.value.original_installer_observations ?? {})) {
    need(["exit", "output"].includes(event), "internal_update.managed_predecessor_not_settled");
    const observed = (await pinnedManagedJson(workspace, reference, report.counters)).value;
    need(observed.kind === "original_installer_process_observation" && observed.pid === oldInstaller[0].pid
      && samePath(observed.executable, original.value.input_installer) && observed.business_verdict_changed === false
      && observed.event === (event === "exit" ? "process-exit" : "output-completion")
      && isDeepStrictEqual(observed.facts, event === "exit" ? settlement.value.original_installer_natural_exit : settlement.value.installer_output_completion),
    "internal_update.managed_predecessor_not_settled");
  }
  need(exactKeys(settlement.value.original_installer_observations, ["exit", "output"]), "internal_update.managed_predecessor_not_settled");
  context.managedSourceDescriptor = descriptor;
  context.managedBaseCandidate = resolve(original.value.candidate);
  need(inside(resolve(workspace, "build"), context.managedBaseCandidate), "internal_update.managed_derivation_base_outside_scope");
  report.managed_source = { kind: "a08_committed_history_with_new_managed_identity", original: original.reference,
    supplement: supplement.reference, settlement: settlement.reference, history, source_active_descriptor: descriptor.reference,
    source_activation: descriptor.value, installation_base_build_id: A07_BUILD_ID, original_identity_relogin_claimed: false,
    scope: "Original a07-to-a08 commit, owner preservation and conversation remain historical passed subphases in unchanged HOLD receipts. This run creates and reopens one new normal identity and one notebook; it does not reauthenticate the original owner." };
}

async function inspectManagedDerivation(context, paths, report) {
  const { expected, workspace } = context;
  const { stdout } = await runParserFile(process.env.YICHEN_VERIFY_PYTHON || "python", ["-I", "-B", "-c", RAW_WORKER_DERIVATION_PARSER,
    workspace, context.managedBaseCandidate, paths.candidate, expected.baselineBuildId, expected.baselineManifestSha256,
    expected.buildId, expected.manifestSha256], { windowsHide: true, timeout: 60_000, maxBuffer: 4 * 1024 * 1024 });
  const derivation = JSON.parse(stdout);
  need(derivation.kind === "raw_worker_candidate_derivation_validation" && derivation.schema_version === 1
    && derivation.status === "verified_metadata_and_inventory_projection" && derivation.base_build_id === expected.baselineBuildId
    && derivation.child_build_id === expected.buildId && derivation.child_manifest_sha256 === expected.manifestSha256
    && derivation.base_manifest_sha256 === expected.baselineManifestSha256 && derivation.runtime_acceptance_inherited === false
    && derivation.compatibility_runtime_validated === false && isDeepStrictEqual(derivation.validated_from_build_ids, [A07_BUILD_ID, A08_BUILD_ID]),
  "internal_update.managed_raw_worker_derivation_required");
  report.raw_worker_derivation = derivation;
}

export async function prepareSession(context) {
  const { workspace, expected } = context;
  const observeCopy = process.env[COPY_OBSERVATION_ENV] === "1";
  let hooks = context.hooks ?? {};
  need(!context.prepared && !context.peer && !context.update, "internal_update.session_already_prepared");
  const protocol = startupProtocol(expected), legacy = lineageStep(expected);
  const authority = context[A09_LINEAGE_AUTHORITY];
  need(!legacy || authority?.step === legacy.target.label, "internal_update.a09_lineage_step_invalid");
  // V2 cannot trust caller-supplied roots/pointers or reuse the old A08 receipt shape.
  need(protocol !== 2 || (!expected.managedSource && !expected.sourceActivation
    && !expected.sourceProgramRoot && !expected.installationBaseBuildId && !expected.sourceDescriptorSha256
    && (!expected.a09History || a09Handoff(expected) && !expected.ownerHooks && !hooks.beforeUpgrade && !hooks.afterUpgrade)),
  "internal_update.short_managed_history_required");
  need(!expected.a09History || protocol === 2 && authority?.history === expected.a09History,
    "internal_update.a09_lineage_authority_missing");
  context.started = performance.now();
  const freshPath = resolve(workspace, expected.freshReceipt);
  need(inside(resolve(workspace, ".validation"), freshPath), "internal_update.fresh_receipt_outside_scope");
  const freshCounters = a09Counters();
  const isLineage = Boolean(legacy || expected.a09History);
  const pinnedFresh = isLineage
    ? await pinnedManagedJson(workspace, { path: freshPath, sha256: expected.freshReceiptSha256 }, freshCounters) : null;
  if (!pinnedFresh) await ordinaryChain(resolve(workspace), dirname(freshPath), freshCounters);
  const fresh = pinnedFresh?.value ?? await jsonFile(freshPath, freshCounters);
  const freshBase = Boolean(expected.managedSource || isLineage);
  need(fresh.kind === "internal_release_fresh_acceptance" && fresh.status === "passed"
    && fresh.build_id === (freshBase ? A07_BUILD_ID : expected.baselineBuildId)
    && fresh.manifest_sha256 === (freshBase ? A07_MANIFEST_SHA256 : expected.baselineManifestSha256),
    "internal_update.actual_fresh_receipt_required");
  const paths = pathsFor(workspace, { ...expected, installation: fresh.installed_program });
  const report = { schema_version: 1, kind: protocol === 2 ? SHORT_UPDATE_KIND
    : legacy ? A09_LINEAGE_KIND : expected.managedSource ? MANAGED_NOTEBOOK_UPDATE_KIND : "internal_release_same_schema_update",
    status: "running", started_at_utc: new Date().toISOString(),
    ...(protocol === 2 ? { startup_protocol: 2 } : {}),
    ...(legacy ? { lineage_step: legacy.target.label } : {}),
    installation: paths.installation, candidate: paths.candidate, input_installer: paths.installer, backup_root: paths.backup,
    data: paths.data, evidence: paths.root, checks: [], commands: [], processes: [],
    counters: { path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0, file_sha256_calls: 0, byte_sha256_calls: 0,
      native_calls: 0, original_update_attempts: 0, business_retries: 0, model_calls_issued: 0,
      ...(isLineage ? { identity_creates: 0 } : {}) },
    boundary: "Actual internal same-schema EXE default-Data adoption. Fresh synthetic identity and original Windows protected store; no imported test Data, arbitrary old-build support or real-owner content claim." };
  report.input_receipts = { fresh: pinnedFresh?.reference ?? { path: freshPath, sha256: await fileHash(freshPath, report.counters) } };
  let lineageOwner, sourcePointer;
  if (legacy) {
    need(samePath(paths.root, a09StepPaths(paths, legacy.target).root) && !expected.sourceActivation && !expected.sourceProgramRoot
      && !expected.installationBaseBuildId && !expected.sourceDescriptorSha256 && !hooks.beforeUpgrade && !hooks.afterUpgrade,
    "internal_update.a09_lineage_step_invalid");
    await bindA09FreshEvidence(paths, pinnedFresh, report.counters);
    if (legacy.target.build === A09_BUILD_ID) {
      const prior = authority.prior;
      sourcePointer = await pinnedManagedJson(workspace, { path: resolve(paths.installation, "active-release.json"),
        sha256: prior.references.descriptor.sha256 }, report.counters);
      need(isDeepStrictEqual(sourcePointer.value, prior.descriptor) && sourcePointer.value.active_build_id === A08_BUILD_ID
        && sourcePointer.value.previous_build_id === null && await absent(resolve(paths.data, PENDING))
        && await absent(resolve(paths.installation, ".r")), "internal_update.a09_lineage_live_selection_changed");
      Object.assign(expected, { sourceActivation: prior.descriptor, sourceDescriptorSha256: sourcePointer.reference.sha256,
        sourceProgramRoot: releaseSlot(paths.installation, A08_BUILD_ID, 1), installationBaseBuildId: A07_BUILD_ID });
      lineageOwner = prior.owner;
    }
    report.boundary = "One exact predecessor transaction using the original installer and retained Data. No owner fixtures, conversation, voice inference or historical receipt reuse.";
  }
  if (expected.a09History) {
    const history = await inspectA09ManagedSource(workspace, paths, pinnedFresh, expected.a09History, report.counters);
    const { reference, owner, sourcePointer: pointer, ...source } = history;
    Object.assign(expected, source);
    lineageOwner = owner;
    sourcePointer = pointer;
    report.a09_managed_history = { reference, source_active_descriptor: pointer.reference, owner,
      scope: "New A07 fresh, then the two original installers on that same isolated installation. No historical HOLD converted into an accepted result." };
    report.boundary = "Exact v1 A07 base/A08 retained/A09 active handoff to protocol 2. Authenticated readback reuses the one original lineage owner; no second identity, imported Data or A: installation.";
    hooks = await import("../verify/internal-release-owner-readback.mjs");
  }
  if (lineageOwner) {
    const auth = authority.auth;
    need(typeof auth?.account === "string" && typeof auth?.passphrase === "string" && auth.passphrase.length > 0
      && isDeepStrictEqual(publicLineageOwner(auth.original, auth.account), lineageOwner), "internal_update.a09_lineage_owner_changed");
    report.lineage_identity = structuredClone(lineageOwner);
    Object.assign(context, { account: auth.account, passphrase: auth.passphrase, original: auth.original });
  }
  if (expected.managedSource) {
    await inspectManagedSource(context, paths, report);
    report.boundary = report.managed_source.scope;
  }
  const expectation = await inspectSeal(paths, expected, report, {
    existingOwner: Boolean(expected.managedSource) || lineageExistingOwner(expected),
    sourceActivation: expected.managedSource || isLineage ? expected.sourceActivation ?? null : null, observeCopy,
  });
  if (expected.managedSource) {
    need(report.persistent_catalog.transition_scope === "same_contract", "internal_update.managed_owner_contract_changed");
    await inspectManagedDerivation(context, paths, report);
    hooks = await import("../verify/internal-release-owner-readback.mjs");
  }
  if (expected.ownerHooks) {
    const path = resolve(workspace, expected.ownerHooks);
    need(inside(resolve(workspace, "tools/verify"), path) || inside(resolve(workspace, "tools/release"), path), "internal_update.owner_hook_outside_tools");
    await ordinary(path, "file", report.counters);
    hooks = await import(pathToFileURL(path).href);
    need(typeof hooks.beforeUpgrade === "function" && typeof hooks.afterUpgrade === "function", "internal_update.owner_hooks_invalid");
  }
  await ordinaryChain(paths.workspace, dirname(paths.root), report.counters);
  if (isLineage) need(!(samePath(paths.root, paths.fixtureRoot) || inside(paths.fixtureRoot, paths.root)),
    "internal_update.a09_lineage_evidence_path_invalid");
  await mkdir(paths.root);
  if (expected.managedSource) {
    const path = resolve(paths.root, "source-active-release.json"), source = context.managedSourceDescriptor;
    await writeFile(path, source.bytes, { flag: "wx" });
    report.managed_source.frozen_active_descriptor = { path, sha256: source.reference.sha256 };
    Object.assign(report.counters, { identity_creates: 0, notebook_commits: 0, model_chat_calls: 0 });
  }
  Object.assign(context, { paths, report, hooks });
  context.native = await import("../verify/native-session.mjs");
  context.native.assertNativePrerequisites();
  if (context.temporaryRoot) await ordinary(context.temporaryRoot, "directory", report.counters);
  if (observeCopy) {
    context.copyObservation = { expectation };
    report.copy_observation = { schema_version: 1, status: "unknown", reason: "original_preview_not_observed" };
  }
  if (!lineageOwner) {
    context.account = `internal-update-${randomBytes(8).toString("hex")}`;
    context.passphrase = `Synthetic-Internal-${randomBytes(24).toString("hex")}`;
  }
  if (expected.a09History) {
    const claim = resolve(dirname(paths.fixtureRoot), "v2-upgrade-attempt.claim.json");
    await writeFile(claim, JSON.stringify({ schema_version: 1, kind: "one_a09_short_slot_attempt_not_result",
      history: report.a09_managed_history.reference, source_descriptor: sourcePointer.reference, target_build_id: expected.buildId,
      evidence_root: paths.root, automatic_reclaim_permitted: false }) + "\n", { flag: "wx" });
    const path = resolve(paths.root, "source-active-release.json");
    await writeFile(path, sourcePointer.bytes, { flag: "wx" });
    report.a09_managed_history.frozen_active_descriptor = { path, sha256: sourcePointer.reference.sha256 };
    report.a09_managed_history.attempt_claim = claim;
  }
  Object.assign(context, { prepared: true, phase: "prepared" });
  bindSessionOperations(context);
  await context.persistProgress();
  return context;
}

function enterPhase(context, previous, next) {
  need(context.prepared === true && context.phase === previous, "internal_update.phase_already_attempted_no_replay");
  context.phase = next; context.report.stage = next;
}

function ownerContext(context) {
  context.ownerHookContext ??= {};
  const { person_id, device_id, personal_workspace_id } = context.original;
  return Object.assign(context.ownerHookContext, { native: context.native, peer: context.peer, call: context.call,
    report: context.report, paths: context.paths,
    identity: { person_id, device_id, account_name: context.account },
    m00InitializationOwner: context.report.kind === "internal_release_same_schema_update" || context.report.kind === SHORT_UPDATE_KIND
      ? { person_id, device_id, personal_workspace_id } : undefined });
}

function requireOutputCompletion(value) {
  need(value?.complete === true && value.timed_out === false && isDeepStrictEqual(value.missing_facts, [])
    && value.child_exit?.code === 0 && value.child_exit.signal === null
    && value.child_close?.code === 0 && value.child_close.signal === null,
    "internal_update.original_owned_output_incomplete");
}

const timestampFact = (value) => typeof value === "string" && /^\d{4}-\d\d-\d\dT[0-9:.]+Z$/.test(value) ? value : null;
const exitFact = (value) => ({ code: Number.isInteger(value?.code) ? value.code : null,
  signal: typeof value?.signal === "string" && /^[A-Z0-9]{1,32}$/.test(value.signal) ? value.signal : null,
  ...(value?.spawn_error === true ? { spawn_error: true } : {}),
  ...(timestampFact(value?.observed_at) ? { observed_at: value.observed_at } : {}) });
const errorFact = (value) => value == null ? null : { code: /^[A-Z0-9_]{1,64}$/.test(value.code ?? "") ? value.code : "OBSERVER_ERROR",
  observed_at: timestampFact(value.observed_at) };

function outputCompletionFact(value) {
  const result = { schema_version: 1, kind: "owned_child_completion", pid: Number.isSafeInteger(value?.pid) ? value.pid : null,
    child_exit: value?.child_exit ? exitFact(value.child_exit) : null, child_close: value?.child_close ? exitFact(value.child_close) : null,
    spawn_error: errorFact(value?.spawn_error), child_error: errorFact(value?.child_error),
    first_failure: value?.first_failure ? { ...errorFact(value.first_failure),
      stage: /^(?:spawn|child|(?:stdout|stderr)\.(?:writer|readable))$/.test(value.first_failure.stage ?? "") ? value.first_failure.stage : "observer" } : null,
    missing_facts: Array.isArray(value?.missing_facts) ? value.missing_facts.map((name) =>
      /^(?:child_exit|child_close|owned_child_observation|(?:stdout|stderr)\.[a-z_]+)$/.test(name) ? name : "owned_child_observation") : ["owned_child_observation"],
    complete: value?.complete === true, timed_out: value?.timed_out === true };
  for (const kind of ["stdout", "stderr"]) {
    const lane = value?.[kind] ?? {};
    result[kind] = Object.fromEntries(["readable_present", "readable_end", "readable_close", "writer_present", "writer_finish", "writer_close"]
      .map((key) => [key, lane[key] === true]));
    Object.assign(result[kind], { bytes_observed: Number.isSafeInteger(lane.bytes_observed) && lane.bytes_observed >= 0 ? lane.bytes_observed : null,
      readable_error: errorFact(lane.readable_error), writer_error: errorFact(lane.writer_error) });
  }
  return result;
}

async function readOriginalInstallerDiagnostic(path, pid, code) {
  const { stdout } = await runParserFile(process.env.YICHEN_VERIFY_PYTHON || "python", ["-I", "-B", "-c", INSTALLER_DIAGNOSTIC_PARSER,
    dirname(fileURLToPath(import.meta.url)), path, String(pid), String(code)],
  { windowsHide: true, timeout: 15000, maxBuffer: 262144 });
  const value = JSON.parse(stdout);
  need(value?.schema_version === 1 && value.evidence_role === "observation_only" && value.complete === true
    && value.pid === pid && value.business_exit === code && samePath(value.path, path) && Array.isArray(value.events),
  "internal_update.installer_diagnostic_unproved");
  return value;
}

/** Separate immutable process facts may arrive after a sealed HOLD receipt. */
export function observeInstallerCompletion(context, owned, evidence, label, diagnostic = null) {
  need(/^[a-z][a-z0-9-]{0,63}$/.test(label) && owned?.exit?.then && owned?.completion?.then,
    "internal_update.owned_installer_observation_required");
  const { paths } = context;
  need(samePath(paths.root, evidence) || inside(paths.root, evidence), "internal_update.installer_evidence_outside_scope");
  const pathCounters = { path_lstat_calls: 0, path_realpath_calls: 0 };
  const pending = new Set(), failures = [];
  const write = async (event, facts) => {
    const path = resolve(evidence, `${label}.${event}.json`);
    const task = (async () => {
      await ordinaryChain(paths.workspace, evidence, pathCounters);
      await writeFile(path, JSON.stringify({ schema_version: 1, kind: "original_installer_process_observation",
        event, observed_at_utc: new Date().toISOString(), pid: owned.row.pid ?? null, executable: owned.row.executable,
        process_lifecycle_only: true, business_verdict_changed: false, facts }, null, 2), { flag: "wx" });
    })();
    const handled = task.catch((error) => {
      const failure = { event, code: /^[A-Z0-9_]{1,64}$/.test(error?.code ?? "") ? error.code : "EVIDENCE_WRITE_FAILED" };
      failures.push(failure); process.exitCode = 1;
      console.error(JSON.stringify({ code: "internal_update.installer_observation_write_failed", label, ...failure }));
    });
    pending.add(handled);
    try { await handled; } finally { pending.delete(handled); }
  };
  const observation = {
    exitWritten: Promise.resolve(owned.exit).then((value) => write("process-exit", exitFact(value)),
      () => write("process-exit", { observation_failed: true })),
    outputWritten: Promise.resolve(owned.completion).then((value) => write("output-completion", outputCompletionFact(value)),
      () => write("output-completion", { observation_failed: true })),
    failures, async flushObserved() { await Promise.resolve(); await Promise.all([...pending]); } };
  if (diagnostic) {
    const observe = async (naturalExit) => {
      const result = { schema_version: 1, kind: "original_nsis_diagnostic_observation", evidence_role: "observation_only",
        status: "unproved", path: diagnostic.path, pid: owned.row.pid ?? null, natural_exit: exitFact(naturalExit),
        business_verdict_changed: false };
      try {
        need(Number.isSafeInteger(owned.row.pid) && owned.row.pid > 0 && Number.isSafeInteger(naturalExit?.code)
          && naturalExit.signal === null && naturalExit.spawn_error !== true, "internal_update.installer_diagnostic_natural_exit_unproved");
        await ordinaryChain(paths.workspace, evidence, pathCounters);
        result.diagnostic = await readOriginalInstallerDiagnostic(diagnostic.path, owned.row.pid, naturalExit.code);
        result.status = "observed";
      } catch { result.code = "internal_update.installer_diagnostic_unproved"; }
      await write("installer-diagnostic-observation", result);
      if (failures.some((failure) => failure.event === "installer-diagnostic-observation"))
        return { ...result, status: "unproved", code: "internal_update.installer_diagnostic_observation_write_failed" };
      return result;
    };
    observation.diagnosticWritten = Promise.resolve(owned.exit).then(observe, () => observe(null));
    diagnostic.observation = observation.diagnosticWritten;
  }
  (context.installerObservations ??= []).push(observation);
  (context.report.process_observation_artifacts ??= []).push({ label,
    exit: resolve(evidence, `${label}.process-exit.json`), output: resolve(evidence, `${label}.output-completion.json`),
    scope: "Independent original process/EOF facts, including late observations; never a replacement for the business receipt." });
  return observation;
}

async function launchInstaller(context, executable, args, evidence, label, scope, diagnostic = null) {
  const { paths, report } = context;
  need(/^[a-z][a-z0-9-]{0,63}$/.test(label) && (samePath(paths.root, evidence) || inside(paths.root, evidence)),
    "internal_update.installer_evidence_outside_scope");
  await ordinaryChain(paths.workspace, evidence, report.counters);
  const files = [executable];
  if (samePath(executable, paths.installer)) {
    files.push(`${paths.installer}.json`);
    if (report.installer_declaration?.cpu_data_companion != null) files.push(`${paths.installer}.cpu-data.zip`);
  }
  const metadata = [];
  for (const path of files) {
    const info = await ordinary(path, "file", report.counters);
    metadata.push({ path, length: info.size, modified_at_utc: info.mtime.toISOString() });
  }
  const actualUpdate = samePath(executable, paths.installer);
  await writeFile(resolve(evidence, `${label}.launch.json`), JSON.stringify({ schema_version: 1,
    kind: "planned_original_installer_launch", scope, executable, args, cwd: paths.workspace, files: metadata,
    environment_not_recorded: true, extra_package_hash_performed: false,
    expected_candidate_build_id: context.expected.buildId, observer_budgets: INSTALLER_OBSERVATION_BUDGETS,
    declared_installer_sha256: context.expected.installerSha256 ?? null,
    declared_companion: samePath(executable, paths.installer) ? report.installer_declaration?.cpu_data_companion ?? null : null,
    recorded_before_spawn: true }, null, 2), { flag: "wx" });
  const env = context.environment(resolve(paths.root, "profile-a02"), context.nextPort ?? 0);
  delete env.YICHEN_DATA_ROOT;
  if (actualUpdate) report.counters.original_update_attempts++;
  else report.counters.candidate_helper_preflights = (report.counters.candidate_helper_preflights ?? 0) + 1;
  const owned = context.native.startOwned(executable, args, { cwd: paths.workspace, env }, evidence, label);
  if (actualUpdate) context.update = owned;
  report.processes.push(owned.row);
  observeInstallerCompletion(context, owned, evidence, label, diagnostic);
  return owned;
}

export async function startObservedUpdateInstaller(context, label) {
  const { paths, report } = context;
  need(!context.update && context.report.counters.original_update_attempts === 0,
    "internal_update.original_installer_already_attempted_no_replay");
  need(context.installerEligibility?.status === "passed" && context.installerEligibility.candidate_build_id === context.expected.buildId,
    "internal_update.candidate_helper_eligibility_required");
  need(/^[a-z][a-z0-9-]{0,63}$/.test(label), "internal_update.installer_evidence_outside_scope");
  const declaration = report.installer_declaration ?? {};
  const supported = Object.hasOwn(declaration, "installer_diagnostic_schema_version");
  if (supported) need(Number.isInteger(declaration.installer_diagnostic_schema_version) && declaration.installer_diagnostic_schema_version === 1,
    "internal_update.installer_diagnostic_capability_invalid");
  const diagnostic = supported ? { path: resolve(paths.root, `${label}.installer-diagnostic.ini`),
    artifact: resolve(paths.root, `${label}.installer-diagnostic-observation.json`) } : null;
  if (diagnostic) {
    await ordinaryChain(paths.workspace, paths.root, report.counters);
    need(diagnostic.path.length <= 768 && inside(paths.root, diagnostic.path) && await absent(diagnostic.path) && await absent(diagnostic.artifact),
      "internal_update.installer_diagnostic_destination_not_new");
    context.installerDiagnostic = diagnostic;
  }
  report.installer_diagnostics = { supported, requested: supported, schema_version: supported ? 1 : null,
    status: supported ? "requested" : "legacy_unsupported", evidence_role: "observation_only",
    ...(diagnostic ? { path: diagnostic.path, observation_artifact: diagnostic.artifact } : {}) };
  const args = ["/S", "/UPDATE", `/TARGET=${paths.installation}`, `/BACKUP=${paths.backup}`,
    `/RECEIPT=${paths.receipt}`, `/RESULT=${paths.result}`, "/CONFIRMUPDATE"];
  if (diagnostic) args.push(`/DIAGNOSTIC=${diagnostic.path}`);
  return launchInstaller(context, paths.installer, args, paths.root, label, "actual_nsis_update_not_diagnostic_preview", diagnostic);
}

/** Poll only read-only evidence; a dead original child cannot consume the full budget. */
export async function waitForInstallerStage(context, evidenceReady, { timeoutMs, earlyExitCode, timeoutCode = "internal_update.observation_unknown",
  evidenceFirst = false, now = Date.now, pause = (milliseconds) => context.native.delay(milliseconds) } = {}) {
  need(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= Math.max(
    INSTALLER_OBSERVATION_BUDGETS.preparation_ms, INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms),
    "internal_update.installer_observation_bound_invalid");
  const owned = context.update;
  need(owned?.exit?.then, "internal_update.owned_installer_observation_required");
  let ended = owned.row.exit || owned.row.spawn_error;
  const exit = Promise.resolve(owned.exit).then(() => { ended = true; }, () => { ended = true; });
  const alive = () => need(!ended && !owned.row.exit && !owned.row.spawn_error, earlyExitCode);
  const deadline = now() + timeoutMs;
  for (;;) {
    if (!evidenceFirst) alive();
    if (await evidenceReady()) return;
    alive();
    need(now() < deadline, timeoutCode);
    await Promise.race([pause(Math.min(INSTALLER_OBSERVATION_BUDGETS.poll_ms, deadline - now())), exit]);
  }
}

export async function preflightInstallerEligibility(context) {
  need(context.prepared === true && ["baseline_registered", "inherited_owner_ready"].includes(context.phase)
    && !context.installerEligibility, "internal_update.eligibility_already_attempted_no_replay");
  const { paths, report, expected } = context;
  const root = resolve(paths.root, "candidate-helper-preflight");
  const receipt = resolve(root, "candidate-preview.json"), ini = resolve(root, "candidate-preview.ini");
  const record = context.installerEligibility = report.candidate_helper_preflight = { schema_version: 1,
    kind: "candidate_helper_readonly_eligibility_not_original_exe_preview", status: "running", diagnostic_directory: root,
    candidate_build_id: expected.buildId, actual_exe_preview_performed: false, actual_update_attempts: 0,
    scope: "Read source/candidate via their existing helper CLI; only independent diagnostic preview/INI and process evidence are written. No backup, transaction, activation or business seed." };
  need(inside(paths.root, root), "internal_update.eligibility_output_outside_scope");
  await ordinaryChain(paths.workspace, paths.root, report.counters);
  await mkdir(root);
  const controls = [resolve(paths.installation, "active-release.json"), resolve(paths.installation, "active-release.next.json"), resolve(paths.data, PENDING)];
  const control = async (path) => {
    if (await absent(path)) return null;
    await ordinaryChain(paths.installation, dirname(path), report.counters);
    need((await ordinary(path, "file", report.counters)).size <= 65_536, "internal_update.eligibility_control_size_invalid");
    return readFile(path);
  };
  const controlBytes = await Promise.all(controls.map(control));
  const shortNamespace = resolve(paths.installation, ".r");
  if (startupProtocol(expected) === 2) need(await absent(shortNamespace), "internal_update.short_managed_history_required");
  try {
    need(await absent(paths.backup), "internal_update.eligibility_actual_backup_already_exists");
    const args = ["installer-preview", "--installation-root", paths.installation, "--candidate-root", paths.candidate,
      "--backup-root", root, "--receipt", receipt, "--ui-output", ini];
    const owned = await launchInstaller(context, resolve(paths.candidate, HELPER), args, root, "candidate-helper-preview", "readonly_eligibility_only");
    record.process = { pid: owned.row.pid ?? null, executable: owned.row.executable };
    const exit = await waitBounded(owned.exit, INSTALLER_OBSERVATION_BUDGETS.preparation_ms);
    record.exit = exitFact(exit);
    record.output_completion = outputCompletionFact(await context.native.waitForOwnedCompletion(owned, { timeoutMs: 30000 }));
    need(record.output_completion.complete && !record.output_completion.timed_out && record.output_completion.missing_facts.length === 0,
      "internal_update.eligibility_output_incomplete");
    const observation = context.installerObservations.at(-1);
    await Promise.all([observation.exitWritten, observation.outputWritten]);
    need(observation.failures.length === 0, "internal_update.installer_observation_write_failed");
    const stdout = await jsonFile(resolve(root, "candidate-helper-preview.stdout.log"), report.counters, 65_536);
    record.helper_result = { schema_version: stdout.schema_version, ready: stdout.ready === true,
      outcome: ["rejected", "blocked", "uncertain"].includes(stdout.outcome) ? stdout.outcome : null,
      error_code: /^[a-z][a-z0-9_.]{0,119}$/.test(stdout.error_code ?? "") ? stdout.error_code : null };
    need(exit.code === 0 && exit.signal === null && stdout.ready === true, "internal_update.candidate_helper_preflight_rejected");
    const plan = validatePreview(await jsonFile(receipt, report.counters), { ...paths, backup: root }, expected);
    need(samePath(plan.candidate_root, paths.candidate), "internal_update.eligibility_candidate_mismatch");
    await ordinary(ini, "file", report.counters);
    record.plan = plan;
    record.status = "preview_qualified";
  } catch (error) {
    record.status = "HOLD_rejected_or_unknown_no_replay"; record.failure = safeFailure(error); throw error;
  } finally {
    try {
      const after = await Promise.all(controls.map(control));
      record.maintenance_controls_unchanged = controlBytes.every((bytes, index) => bytes === null ? after[index] === null : bytes.equals(after[index]));
      if (startupProtocol(expected) === 2) record.maintenance_controls_unchanged &&= await absent(shortNamespace);
      record.actual_backup_absent = await absent(paths.backup);
      await Promise.all((context.installerObservations ?? []).map((observation) => observation.flushObserved()));
      await ordinaryChain(paths.workspace, root, report.counters);
      const allowed = new Set(["candidate-preview.json", "candidate-preview.ini", "candidate-helper-preview.launch.json",
        "candidate-helper-preview.stdout.log", "candidate-helper-preview.stderr.log", "candidate-helper-preview.process-exit.json", "candidate-helper-preview.output-completion.json"]);
      record.diagnostic_outputs_only = (await readdir(root, { withFileTypes: true })).every((entry) => allowed.has(entry.name) && entry.isFile() && !entry.isSymbolicLink());
      if (!record.maintenance_controls_unchanged || !record.actual_backup_absent || !record.diagnostic_outputs_only) {
        record.status = "HOLD_rejected_or_unknown_no_replay";
        record.failure = { code: "internal_update.eligibility_side_effect_scope_unknown" };
      } else if (record.status === "preview_qualified") record.status = "passed";
      await writeFile(resolve(root, "qualification.json"), JSON.stringify(record, null, 2), { flag: "wx" });
    } catch (error) {
      record.status = "HOLD_rejected_or_unknown_no_replay";
      record.diagnostic_observation_failure = safeFailure(error);
      throw error;
    }
  }
  need(record.status === "passed", "internal_update.eligibility_side_effect_scope_unknown");
  return record;
}

export async function prepareInheritedOwnerUpdate(context, expected, externalRoot) {
  need(context.prepared && !context.peer && typeof context.passphrase === "string"
    && context.phase === "original_commit_observation_started" && expected.releaseRole === "update"
    && startupProtocol(expected) === 1 && startupProtocol(context.expected) === 1
    && context.expected.baselineBuildId === expected.baselineBuildId
    && context.expected.baselineManifestSha256 === expected.baselineManifestSha256,
  "internal_update.inherited_source_unavailable");
  const previous = { paths: context.paths, report: context.report, expected: context.expected, update: context.update,
    started: context.started, locator: context.locator, plan: context.plan, journalPath: context.journalPath };
  const before = structuredClone(validateOwnerReadbackResult(previous.report.owner_readback?.before, "before_upgrade"));
  requireOutputCompletion(previous.report.baseline_output_completion);
  need(previous.report.baseline_exit_acknowledgement?.kind === "acknowledged"
    && previous.report.baseline_exit_acknowledgement.accepted === true
    && previous.update.row.exit?.code === 2 && previous.update.row.exit.signal === null
    && previous.report.installer_failed_output_completion?.complete === true
    && previous.report.installer_failed_output_completion.timed_out === false
    && isDeepStrictEqual(previous.report.installer_failed_output_completion.missing_facts, []),
  "internal_update.predecessor_outputs_unsettled");
  const blocked = await jsonFile(previous.paths.result, previous.report.counters);
  const blockedJournal = await jsonFile(previous.journalPath, previous.report.counters);
  const priorJournal = await jsonFile(resolve(dirname(previous.journalPath), "maintenance-journal.previous.json"), previous.report.counters);
  const preCopyFailure = (blocked.error_code === "maintenance.file_unreadable" && priorJournal.phase === "waiting_for_cold_stop")
    || (blocked.error_code === "maintenance.program_extensions_require_manual_preservation" && priorJournal.phase === "staging");
  const postBackupCopyFailure = blocked.error_code === "maintenance.copy_failed" && priorJournal.phase === "backup_complete"
    && HEX.test(blockedJournal.inventory_sha256 ?? "") && blockedJournal.activation?.previous != null
    && blockedJournal.program_only_validation === null;
  need(blocked.outcome === "blocked" && (preCopyFailure || postBackupCopyFailure) && blocked.application_started === false
    && blocked.current_build_id === expected.baselineBuildId
    && (blocked.active_build_id === null || (postBackupCopyFailure && blocked.active_build_id === expected.baselineBuildId))
    && blockedJournal.phase === "blocked" && (postBackupCopyFailure
      || (blockedJournal.inventory_sha256 === null && blockedJournal.activation === null && blockedJournal.read_only_inspection === null)),
  "internal_update.predecessor_did_not_retain_baseline");

  const paths = pathsFor(context.workspace, { ...expected, installation: previous.paths.installation });
  let sourceActivation = null;
  if (postBackupCopyFailure) {
    sourceActivation = await jsonFile(resolve(paths.installation, "active-release.json"), previous.report.counters);
    need(sourceActivation.schema_version === 1 && sourceActivation.base_build_id === expected.baselineBuildId
      && sourceActivation.active_build_id === null && sourceActivation.previous_build_id === null
      && samePath(sourceActivation.installation_root, paths.installation) && samePath(sourceActivation.data_root, paths.data)
      && isDeepStrictEqual(sourceActivation, blockedJournal.activation.previous),
    "internal_update.original_baseline_anchor_changed");
    expected.sourceActivation = structuredClone(sourceActivation);
  }
  const external = resolve(externalRoot);
  const ordinaryTemp = resolve(process.env.LOCALAPPDATA, "Temp");
  need(inside(ordinaryTemp, external) && samePath(paths.freshReceipt, previous.paths.freshReceipt),
    "internal_update.external_backup_or_source_invalid");
  paths.backup = resolve(external, "backup");
  paths.receipt = resolve(paths.backup, "installer-preview.json");
  paths.result = resolve(paths.backup, "installer-result.json");
  paths.started = resolve(paths.backup, "installer-result.started.json");
  const baselineExitEvidence = previous.report.inherited_baseline_exit_evidence
    ?? { receipt_path: resolve(previous.paths.root, "receipt.json") };
  const beforeEvidence = previous.report.owner_readback_evidence?.before
    ?? { receipt_path: resolve(previous.paths.root, "owner-readback-before.json") };
  const report = { schema_version: 1, kind: "internal_release_same_schema_update", status: "running",
    started_at_utc: new Date().toISOString(), installation: paths.installation, candidate: paths.candidate,
    input_installer: paths.installer, backup_root: paths.backup, data: paths.data, evidence: paths.root,
    source_activation: sourceActivation,
    checks: [], commands: [], processes: [{ ...structuredClone(context.baselineOwned.row),
      inherited_from_receipt: baselineExitEvidence.receipt_path }],
    counters: { path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0, file_sha256_calls: 0, byte_sha256_calls: 0,
      native_calls: 0, original_update_attempts: 0, business_retries: 0, model_calls_issued: 0 },
    input_receipts: structuredClone(previous.report.input_receipts),
    synthetic_identity: structuredClone(previous.report.synthetic_identity), owner_readback: { before },
    owner_readback_evidence: { before: structuredClone(beforeEvidence) },
    baseline_natural_exit: structuredClone(previous.report.baseline_natural_exit),
    baseline_exit_acknowledgement: structuredClone(previous.report.baseline_exit_acknowledgement),
    baseline_output_completion: structuredClone(previous.report.baseline_output_completion),
    inherited_baseline_exit_evidence: structuredClone(baselineExitEvidence),
    predecessor: { receipt_path: resolve(previous.paths.root, "receipt.json"), result_path: previous.paths.result,
      journal_path: previous.journalPath, outcome: blocked.outcome, error_code: blocked.error_code,
      counters: structuredClone(previous.report.counters) },
    prior_blocked_attempts: [...(context.priorUpdateSessions ?? []), previous].map((item) => ({
      receipt_path: resolve(item.paths.root, "receipt.json"), result_path: item.paths.result, journal_path: item.journalPath,
      candidate_build: item.expected.buildId, original_update_attempts: item.report.counters.original_update_attempts })),
    boundary: "One new normal same-schema update of the original selected nonempty F4 baseline after settled blocked attempts. Partial failed slots remain untouched. Original identity, owner-before and normal exit are inherited, not replayed. Counters describe this transaction; each prior attempt remains separate." };
  await inspectSeal(paths, expected, report, { existingOwner: true, sourceActivation });
  await ordinaryChain(ordinaryTemp, dirname(external), report.counters);
  if (await absent(external)) await mkdir(external);
  await ordinary(external, "directory", report.counters);
  await ordinaryChain(paths.workspace, dirname(paths.root), report.counters);
  await mkdir(paths.root);
  previous.report.installer_blocked_result = blocked;
  previous.report.last_failure = { stage: "commit", code: "internal_update.installer_not_plain_committed" };
  await finalizeSession(context);
  previous.report = structuredClone(previous.report);
  report.predecessor.counters = structuredClone(previous.report.counters);
  (context.priorUpdateSessions ??= []).push(previous);
  Object.assign(context, { paths, report, expected, started: performance.now(), update: null, plan: null, locator: null,
    journalPath: null, phase: "inherited_owner_ready", stagedFailures: [], installerEligibility: null });
  bindSessionOperations(context);
  ownerContext(context).nativeOwnerIntentsArtifact = before.native_owner_intents_artifact;
  await context.persistProgress();
  return report;
}

export async function startInheritedUpdate(context) {
  if (!context.installerEligibility) await preflightInstallerEligibility(context);
  need(context.installerEligibility.status === "passed" && context.installerEligibility.candidate_build_id === context.expected.buildId,
    "internal_update.candidate_helper_eligibility_required");
  enterPhase(context, "inherited_owner_ready", "original_update_attempted");
  const { native, paths, report, expected } = context;
  context.nextPort = await native.availablePort();
  await context.check("single-normal-update-of-already-cold-original-owner-data", async () => {
    await mkdir(paths.backup);
    context.update = await startObservedUpdateInstaller(context, "actual-program-update");
    await waitForInstallerStage(context, async () => !(await absent(paths.started)) && !(await absent(paths.receipt)),
      { timeoutMs: INSTALLER_OBSERVATION_BUDGETS.preparation_ms, earlyExitCode: "internal_update.installer_ended_before_attempt_evidence" });
    context.locator = await jsonFile(paths.started, report.counters);
    context.journalPath = validateAttempt(context.locator, paths, expected);
    context.plan = validatePreview(await jsonFile(paths.receipt, report.counters), paths, expected);
    report.preview = context.plan; report.attempt = context.locator;
  });
  context.phase = "baseline_closed_waiting_commit";
  await context.persistProgress();
  return report.attempt;
}

function requireLineageLockedIdentity(initial, original, account, paths) {
  const rows = initial?.identities, row = rows?.[0];
  need(initial?.phase === "locked" && !initial.person_id && !initial.device_id && initial.identity_count === 1
    && Array.isArray(rows) && rows.length === 1 && row?.person_id === original.person_id && row.account_name === account
    && samePath(row.package_path, resolve(paths.data, "identities", original.person_id, "formal.yid")),
  "internal_update.a09_lineage_locked_identity_changed");
}

async function reopenA09LineageBaseline(context) {
  const { paths, expected, native, environment, report, call, account, original, passphrase } = context;
  const source = expected.sourceProgramRoot, executable = resolve(source, "yichen.exe");
  const port = await native.availablePort();
  const owned = context.baselineOwned = native.startOwned(executable, [], {
    cwd: source, env: environment(resolve(paths.root, "profile-a01"), port),
  }, paths.root, "baseline-a01");
  report.processes.push(owned.row);
  context.peer = await native.connectNative(port, report, owned, "http://tauri.localhost/");
  (context.verifierCdpPeers ??= new Set()).add(context.peer);
  const observed = await native.findOwnedProcess(executable);
  need(ownedLineageProcess(observed, executable) && observed.pid === owned.row.pid, "internal_update.a09_lineage_source_process_changed");
  report.baseline_process = observed;
  requireLineageLockedIdentity(await call("identity_auth_status", "identity.auth_status", {}), original, account, paths);
  const login = await call("identity_login", "identity.login", { account_name: account, passphrase });
  need(login.device_created === false && login.status?.phase === "authenticated" && login.status.session_kind === "formal_device"
    && isDeepStrictEqual(publicLineageOwner(login.status, account), report.lineage_identity), "internal_update.a09_lineage_owner_changed");
  const version = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
  need(version.release?.build_id === expected.baselineBuildId && samePath(version.program_root, source)
    && samePath(version.installation_root, paths.installation) && samePath(version.data_root, paths.data) && version.pending === null,
  "internal_update.baseline_native_binding_mismatch");
  need(await readFile(resolve(paths.data, "internal-update-preservation.txt"), "utf8") === SENTINEL,
    "internal_update.preservation_probe_changed");
  await ordinary(resolve(paths.data, "internal-update-empty"), "directory", report.counters);
  report.synthetic_identity = { person_id: original.person_id, device_id: original.device_id,
    original_owner_reauthenticated: true, password_persisted: false, new_identity_created: false };
}

export async function startAndRegisterBaseline(context) {
  enterPhase(context, "prepared", "baseline_registration_attempted");
  const { native, paths, report, expected, call, check, environment, account, passphrase } = context;
  if (lineageExistingOwner(expected)) {
    await check("normal-existing-a09-lineage-owner-login", () => reopenA09LineageBaseline(context));
    context.phase = "baseline_registered"; await context.persistProgress(); return report.synthetic_identity;
  }
  await check("normal-a01-default-data-registration-and-owned-backup", async () => {
      const port = await native.availablePort();
      if (expected.managedSource) { report.source_debug_port = port; await context.persistProgress(); }
      const sourceRoot = expected.sourceProgramRoot ?? paths.installation;
      const owned = context.baselineOwned = native.startOwned(resolve(sourceRoot, "yichen.exe"), [], { cwd: sourceRoot,
        env: environment(resolve(paths.root, "profile-a01"), port) }, paths.root, "baseline-a01");
      report.processes.push(owned.row);
      context.peer = await native.connectNative(port, report, owned);
      (context.verifierCdpPeers ??= new Set()).add(context.peer);
      const initial = await call("identity_auth_status", "identity.auth_status", {});
      need(initial.phase === "locked" && !initial.person_id && !initial.device_id
        && (expected.managedSource ? Number.isSafeInteger(initial.identity_count) && initial.identity_count >= 1 : initial.identity_count === 0),
      "internal_update.identity_not_fresh");
      if (expected.managedSource) {
        const claimPath = resolve(paths.workspace, ".validation", `managed-notebook-${report.managed_source.source_active_descriptor.sha256}-${expected.buildId}.claim.json`);
        const bytes = Buffer.from(JSON.stringify({ schema_version: 1, kind: "one_managed_notebook_update_attempt_not_result",
          source_descriptor: report.managed_source.frozen_active_descriptor, target_build_id: expected.buildId,
          evidence_root: paths.root, automatic_reclaim_permitted: false }, null, 2) + "\n");
        await writeFile(claimPath, bytes, { flag: "wx" });
        report.managed_source.attempt_claim = { path: claimPath, sha256: hashBytes(bytes) };
        report.managed_registration = { initial_identity_count: initial.identity_count, password_persisted: false,
          original_identity_relogin_claimed: false };
        report.counters.identity_creates++;
        await context.persistProgress();
      }
      if (expected.a09LineageStep === "a08") report.counters.identity_creates++;
      const created = await call("identity_create", "identity.create", { account_name: account, display_name: "Synthetic Internal update acceptance",
        device_name: "Synthetic Windows update device", passphrase });
      need(created.status?.phase === "backup_confirmation_required" && created.device_created === true
        && ID.test(created.status.person_id ?? "") && ID.test(created.status.device_id ?? ""),
        "internal_update.normal_registration_failed");
      const packagePath = resolve(paths.data, "identities", created.status.person_id, "formal.yid");
      need(samePath(created.package_location, packagePath), "internal_update.export_package_scope_mismatch");
      await ordinaryChain(paths.data, dirname(packagePath), report.counters);
      const packageInfo = await ordinary(packagePath, "file", report.counters);
      need(packageInfo.size > 0 && packageInfo.size <= 8 * 1024 * 1024, "internal_update.export_package_size_invalid");
      const exported = resolve(paths.root, "synthetic-identity-backup.yid");
      await copyFile(packagePath, exported, constants.COPYFILE_EXCL);
      await ordinary(exported, "file", report.counters);
      const bytes = await readFile(packagePath);
      need(bytes.equals(await readFile(exported)), "internal_update.export_copy_changed");
      const confirmed = await call("identity_confirm_backup", "identity.confirm_backup", {});
      const original = context.original = confirmed.status;
      need(original?.phase === "authenticated" && original.session_kind === "formal_device"
        && original.person_id === created.status.person_id && original.device_id === created.status.device_id,
        "internal_update.normal_confirmation_failed");
      report.synthetic_identity = { person_id: original.person_id, device_id: original.device_id, password_persisted: false,
        backup_outside_data: true, backup_bytes_equal: true };
      const version = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
      need(version.release?.build_id === expected.baselineBuildId && samePath(version.program_root, sourceRoot)
        && samePath(version.installation_root, paths.installation) && samePath(version.data_root, paths.data) && version.pending === null,
        "internal_update.baseline_native_binding_mismatch");
      if (expected.a09LineageStep === "a08") {
        const owner = publicLineageOwner(original, account);
        need(completeLineageOwner(owner) && original.identity_count === 1, "internal_update.a09_lineage_owner_changed");
        const observed = await native.findOwnedProcess(resolve(sourceRoot, "yichen.exe"));
        need(ownedLineageProcess(observed, resolve(sourceRoot, "yichen.exe")) && observed.pid === owned.row.pid,
          "internal_update.a09_lineage_source_process_changed");
        report.baseline_process = observed;
        report.lineage_identity = owner;
        context[A09_LINEAGE_AUTHORITY].auth = { account, passphrase, original };
      }
      if (expected.managedSource) {
        const auth = await call("identity_auth_status", "identity.auth_status", {});
        need(auth.identity_count === initial.identity_count + 1 && auth.person_id === original.person_id
          && auth.device_id === original.device_id && /^[a-f0-9]{32}$/.test(auth.personal_workspace_id ?? ""),
        "internal_update.managed_registration_count_invalid");
        report.managed_registration = { ...report.managed_registration, normal_formal_device: true,
          identity_count_after: auth.identity_count, person_id: auth.person_id, device_id: auth.device_id, workspace_id: auth.personal_workspace_id };
        need(await readFile(resolve(paths.data, "internal-update-preservation.txt"), "utf8") === SENTINEL,
          "internal_update.preservation_probe_changed");
        await ordinary(resolve(paths.data, "internal-update-empty"), "directory", report.counters);
      } else {
        await writeFile(resolve(paths.data, "internal-update-preservation.txt"), SENTINEL, { flag: "wx" });
        await mkdir(resolve(paths.data, "internal-update-empty"));
      }
  });
  context.phase = "baseline_registered"; await context.persistProgress(); return report.synthetic_identity;
}

export async function seedOwners(context) {
  if (context.prepared && context.phase === "baseline_registered" && !context.installerEligibility) await preflightInstallerEligibility(context);
  need(context.installerEligibility?.status === "passed" && context.installerEligibility.candidate_build_id === context.expected.buildId,
    "internal_update.candidate_helper_eligibility_required");
  enterPhase(context, "baseline_registered", "owner_seed_attempted");
  await context.check("normal-before-upgrade-owner-readback", async () => {
    if (context.expected.managedSource) {
      context.report.managed_notebook = { before: await context.hooks.seedManagedUpdateNotebook(ownerContext(context)) };
    } else if (context.hooks.beforeUpgrade) {
      context.report.owner_readback = { before: validateOwnerReadbackResult(await context.hooks.beforeUpgrade(ownerContext(context)), "before_upgrade") };
    }
  });
  if (!context.expected.a09LineageStep) await capturePublicCredentialRefsOnce(context);
  context.phase = "owners_seeded"; await context.persistProgress(); return context.report.owner_readback?.before;
}

async function observeOriginalCopy(context, phase) {
  const configured = context.copyObservation;
  if (!configured || configured.disabled) return;
  try {
    if (!configured.observer) {
      if (phase !== "preview_bound") return;
      const row = context.update?.row;
      // The native preview already binds its helper to the selected manifest.
      const original = configured.waiting?.installer === context.update && Number.isSafeInteger(row?.pid)
        && row.pid > 0 && samePath(row.executable, context.paths.installer)
        && context.report.counters.original_update_attempts === 1
        && context.plan.candidate_build_id === context.expected.buildId;
      const scope = original ? bindCopyObservationPaths({
        candidateRoot: context.plan.candidate_root, candidateBuildId: context.plan.candidate_build_id,
        backupRoot: context.paths.backup, journalPath: context.journalPath, sessionId: context.locator.session_id,
        request: configured.waiting.request,
      }) : null;
      configured.observer = createCopyObservation(scope, configured.expectation);
      context.report.copy_observation = configured.observer.receipt;
    }
    await configured.observer.sample(phase);
  } catch {
    configured.disabled = true;
    Object.assign(context.report.copy_observation, { status: "unknown", reason: "copy_observation_unavailable" });
  }
}

async function originalInstallerResultReady(context) {
  const ready = !(await absent(context.paths.result));
  await observeOriginalCopy(context, ready ? "result_visible" : "poll");
  return ready;
}

export async function startUpdateAndCloseBaseline(context) {
  enterPhase(context, "owners_seeded", "original_update_attempted");
  need(context.installerEligibility?.status === "passed" && context.installerEligibility.candidate_build_id === context.expected.buildId,
    "internal_update.candidate_helper_eligibility_required");
  const { native, paths, report, expected, call, check } = context;
  context.nextPort = await native.availablePort();
  if (expected.managedSource) { report.target_debug_port = context.nextPort; await context.persistProgress(); }
  await check("single-real-exe-attempt-observes-original-cold-wait-and-normal-a01-exit", async () => {
      await mkdir(paths.backup);
      const update = context.update = await startObservedUpdateInstaller(context, UPDATE_LAUNCH_LABEL);
      await waitForInstallerStage(context, async () => {
        report.counters.cold_wait_observations = (report.counters.cold_wait_observations ?? 0) + 1;
        if (!(await absent(paths.started))) {
          context.locator = await jsonFile(paths.started, report.counters);
          context.journalPath = validateAttempt(context.locator, paths, expected);
          if (!(await absent(context.journalPath))) {
            await ordinaryChain(paths.backup, dirname(context.journalPath), report.counters);
            const journal = await jsonFile(context.journalPath, report.counters);
            if (journal.phase === "waiting_for_cold_stop") {
              if (context.copyObservation && journal.schema_version === (startupProtocol(expected) === 2 ? 3 : 2)) {
                const { session_id, expected_build_id, candidate_root, backup_root } = journal.request ?? {};
                context.copyObservation.waiting = { installer: update,
                  request: { session_id, expected_build_id, candidate_root, backup_root } };
              }
              return true;
            }
          }
        }
        return false;
      }, { timeoutMs: INSTALLER_OBSERVATION_BUDGETS.preparation_ms, earlyExitCode: "internal_update.installer_ended_before_cold_wait",
        timeoutCode: "internal_update.cold_wait_not_proven" });
      need(!context.peer.childRecord.row.exit && !update.row.exit, "internal_update.cold_wait_not_proven");
      context.plan = validatePreview(await jsonFile(paths.receipt, report.counters), paths, expected);
      if (expected.managedSource) need(isDeepStrictEqual(await jsonFile(resolve(paths.installation, "active-release.json"), report.counters),
        expected.sourceActivation), "internal_update.managed_source_descriptor_changed_before_exit");
      else if (lineageExistingOwner(expected)) {
        const pointer = await pinnedManagedJson(paths.workspace, { path: resolve(paths.installation, "active-release.json"),
          sha256: expected.sourceDescriptorSha256 }, report.counters);
        need(isDeepStrictEqual(pointer.value, expected.sourceActivation), "internal_update.a09_lineage_live_selection_changed");
      }
      else need(await absent(resolve(paths.installation, "active-release.json")), "internal_update.premature_descriptor");
      need((await call("identity_auth_status", "identity.auth_status", {})).phase === "authenticated", "internal_update.old_instance_not_alive");
      report.preview = context.plan; report.attempt = context.locator;
      await observeOriginalCopy(context, "preview_bound");
      await native.normalExit(context.peer, paths.root, "baseline-a01");
      report.baseline_natural_exit = structuredClone(report.natural_exit);
      report.baseline_exit_acknowledgement = structuredClone(report.exit_acknowledgement);
      need(report.baseline_exit_acknowledgement.kind === "acknowledged" && report.baseline_exit_acknowledgement.accepted === true,
        "internal_update.baseline_exit_ack_unproven");
      report.baseline_output_completion = await native.waitForOwnedCompletion(context.baselineOwned, { timeoutMs: 30000 });
      requireOutputCompletion(report.baseline_output_completion); context.peer = null;
      await observeOriginalCopy(context, "baseline_closed");
  });
  context.phase = "baseline_closed_waiting_commit"; await context.persistProgress(); return report.attempt;
}

export async function observeCommit(context) {
  enterPhase(context, "baseline_closed_waiting_commit", "original_commit_observation_started");
  try {
    await waitForInstallerStage(context, () => originalInstallerResultReady(context),
      { timeoutMs: INSTALLER_OBSERVATION_BUDGETS.post_cold_commit_ms, earlyExitCode: "internal_update.installer_ended_before_result",
        evidenceFirst: true });
  } catch (error) {
    await continueOriginalCommitObservation(context, error);
  }
  return readCommittedResult(context);
}

export async function continueOriginalCommitObservation(context, originalError, {
  waitForStage = waitForInstallerStage, now = () => new Date().toISOString(),
} = {}) {
  if (originalError?.gateCode !== "internal_update.observation_unknown") throw originalError;
  const { report, paths, update: owned } = context, child = owned?.child;
  need(context.prepared === true && context.phase === "original_commit_observation_started"
    && context.lateCommitObservationAttempted !== true && typeof context.passphrase === "string" && context.passphrase.length > 0
    && report.counters?.original_update_attempts === 1 && report.processes?.includes(owned?.row)
    && samePath(owned?.row?.executable, paths.installer) && Number.isSafeInteger(child?.pid) && child.pid > 0
    && child.pid === owned.row.pid && child.exitCode === null && child.signalCode === null && child.killed === false
    && owned.row.exit === undefined && !owned.row.spawn_error && owned.exit?.then && owned.completion?.then
    && typeof owned.snapshotCompletion === "function" && owned.snapshotCompletion().first_failure === null,
  "internal_update.original_late_observation_not_owned_or_live");
  context.lateCommitObservationAttempted = true;
  const snapshot = { ...structuredClone(report), status: "HOLD_failed_or_unknown_no_replay",
    failure: { code: "internal_update.observation_unknown" }, completed_at_utc: now(),
    observation_scope: "First 45-minute post-cold observer result. Immutable even if the same original transaction settles later." };
  const bytes = Buffer.from(JSON.stringify(snapshot, null, 2) + "\n");
  const path = resolve(paths.root, "original-commit-observation-first-hold.json");
  await writeFile(path, bytes, { flag: "wx" });
  report.status = snapshot.status;
  report.failure = snapshot.failure;
  report.first_commit_observation_hold = { path, sha256: hashBytes(bytes), immutable: true };
  report.late_original_commit_observation = { status: "read_only_original_wait_started", started_at_utc: now(),
    additional_budget_ms: INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms,
    total_post_cold_observer_bound_ms: INSTALLER_OBSERVATION_BUDGETS.post_cold_commit_ms + INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms,
    original_pid: child.pid, credentials_retained_only_in_original_memory: true, installer_replayed: false };
  await context.persistProgress();
  try {
    await waitForStage(context, () => originalInstallerResultReady(context), {
      timeoutMs: INSTALLER_OBSERVATION_BUDGETS.late_original_commit_ms,
      earlyExitCode: "internal_update.installer_ended_before_result", evidenceFirst: true });
    report.late_original_commit_observation.status = "terminal_evidence_available_not_yet_validated";
  } catch (error) {
    report.late_original_commit_observation.status = "unresolved_no_replay";
    throw error;
  }
}

export async function readCommittedResult(context) {
  enterPhase(context, "original_commit_observation_started", "committed_result_readback_started");
  const { paths, report, expected, check, update, journalPath, plan, locator } = context;
  await check("same-exe-attempt-commits-original-backup-and-first-adoption", async () => {
      const completion = await jsonFile(paths.result, report.counters);
      need(completion?.schema_version === 1 && INSTALLER_OUTCOMES.has(completion.outcome)
        && (completion.phase === null || typeof completion.phase === "string" && /^[a-z][a-z_]{0,63}$/.test(completion.phase))
        && HEX.test(locator?.session_id ?? "") && completion.session_id === locator.session_id
        && typeof journalPath === "string" && typeof locator.journal_path === "string"
        && samePath(completion.journal_path, journalPath) && samePath(completion.journal_path, locator.journal_path)
        && completion.current_build_id === expected.baselineBuildId && completion.candidate_build_id === expected.buildId,
      "internal_update.installer_result_binding_invalid");
      if (completion.outcome !== "committed") {
        const result = report.installer_noncommitted_result = { source: "original_installer_result_file", path: paths.result,
          session_id: locator.session_id, outcome: completion.outcome, phase: completion.phase,
          error_code: typeof completion.error_code === "string" && INSTALLER_ERROR_CODE.test(completion.error_code) ? completion.error_code : null,
          reported_only: true, accepted_as_committed: false };
        throw Object.assign(new Error("internal_update.installer_not_plain_committed"), {
          gateCode: "internal_update.installer_not_plain_committed", originalInstallerResult: result });
      }
      // Only a reported commit may require activation/backup artifacts. The wrapper
      // can still be exiting when its already-bound blocked result becomes visible.
      if (update.row.exit) need(update.row.exit.code === 0 && update.row.exit.signal === null,
        "internal_update.installer_not_plain_committed");
      const journal = await jsonFile(journalPath, report.counters);
      const descriptor = await jsonFile(resolve(paths.installation, "active-release.json"), report.counters);
      const shortRoot = validateCommit(completion, journal, descriptor, plan, locator, paths,
        { ...expected, ownerCatalogTransition: report.persistent_catalog?.transition_scope });
      const session = dirname(journalPath);
      const inventoryPath = resolve(session, "backup-inventory.json");
      const inventory = await jsonFile(inventoryPath, report.counters, 128 * 1024 * 1024);
      need(await fileHash(inventoryPath, report.counters) === journal.inventory_sha256, "internal_update.backup_inventory_hash_changed");
      await verifyBackup(session, inventory, report);
      need(await readFile(resolve(session, "old-data/internal-update-preservation.txt"), "utf8") === SENTINEL
        && await readFile(resolve(paths.data, "internal-update-preservation.txt"), "utf8") === SENTINEL,
      "internal_update.preservation_probe_changed");
      await ordinary(resolve(session, "old-data/internal-update-empty"), "directory", report.counters);
      await ordinary(resolve(paths.data, "internal-update-empty"), "directory", report.counters);
      need(await absent(resolve(paths.data, PENDING)), "internal_update.pending_not_cleared");
      if (shortRoot) report.short_slot_proof = await readShortSelection(paths, session, shortRoot, descriptor, journal, expected, report);
      report.commit = completion;
      report.transaction_proof = { session_id: locator.session_id, phase: journal.phase, inventory_sha256: journal.inventory_sha256,
        data_snapshot_unchanged: true, authenticated_owner_validation: false, first_adoption_previous_build_id: null,
        installation_layout: plan.installation_layout, source_baseline_anchor_reused: expected.sourceActivation != null };
      if (expected.managedSource || lineageExistingOwner(expected)) {
        delete report.transaction_proof.first_adoption_previous_build_id;
        Object.assign(report.transaction_proof, { installation_base_build_id: expected.installationBaseBuildId,
          previous_active_build_id: expected.baselineBuildId, previous_descriptor: journal.activation.previous,
          active_descriptor: descriptor, not_first_adoption: true });
      }
      if (expected.a09LineageStep) {
        const pointer = await readManagedEvidence(paths.workspace, resolve(paths.installation, "active-release.json"), report.counters);
        need(isDeepStrictEqual(pointer.value, descriptor), "internal_update.a09_lineage_live_selection_changed");
        const path = resolve(paths.root, "selected-active-release.json");
        await writeFile(path, pointer.bytes, { flag: "wx" });
        report.lineage_selected_descriptor = { path, sha256: pointer.reference.sha256 };
      }
      if (report.failure?.code === "internal_update.observation_unknown") report.commit_observation_settlement = {
        preserved_failure: structuredClone(report.failure), original_session_id: locator.session_id,
        product_terminal: completion.outcome, original_installer_completion_deferred_until_app_exit: true,
        operation_replayed: false,
        ...(report.first_commit_observation_hold ? { immutable_first_hold: structuredClone(report.first_commit_observation_hold) } : {}) };
  });
  context.phase = "committed"; await context.persistProgress(); return report.commit;
}

export function managedLoginSelection(initial, original, account, paths) {
  const rows = initial?.identities;
  need(initial?.phase === "locked" && Array.isArray(rows) && rows.length === initial.identity_count && rows.length >= 2,
    "internal_update.managed_identity_listing_invalid");
  const selected = rows.filter((row) => row?.account_name === account);
  need(selected.length === 1 && selected[0].person_id === original.person_id
    && samePath(selected[0].package_path, resolve(paths.data, "identities", original.person_id, "formal.yid")),
  "internal_update.managed_explicit_identity_selection_failed");
  return { method: "explicit_in_memory_account_name_not_default_identity", selected_person_id: original.person_id,
    expected_device_id: original.device_id, account_name_sha256: hashBytes(Buffer.from(account)),
    default_person_before_login: initial.default_identity?.person_id ?? null, registered_identity_count: rows.length };
}

export async function readbackAndCloseProbe(context) {
  enterPhase(context, "committed", "probe_login_and_readback_attempted");
  const { native, paths, report, expected, call, check, account, passphrase, original } = context;
  await check("updater-launched-a02-authenticates-the-same-original-device-and-owner-data", async () => {
      const peer = context.peer = await native.connectNative(context.nextPort, report);
      (context.verifierCdpPeers ??= new Set()).add(peer);
      const active = releaseSlot(paths.installation, expected.buildId, startupProtocol(expected));
      const observed = await native.findOwnedProcess(resolve(active, "yichen.exe"));
      report.updated_process = observed;
      const initial = await call("identity_auth_status", "identity.auth_status", {});
      need(initial.phase === "locked" && initial.identity_count === (expected.managedSource ? report.managed_registration.identity_count_after : 1),
        "internal_update.updated_identity_missing");
      if (expected.managedSource) report.managed_login_selection = managedLoginSelection(initial, original, account, paths);
      if (expected.a09LineageStep || expected.a09History) {
        requireLineageLockedIdentity(initial, original, account, paths);
        need(ownedLineageProcess(observed, resolve(active, "yichen.exe"))
          && BigInt(observed.creation_ticks_utc) > BigInt(report.baseline_process.creation_ticks_utc),
        "internal_update.a09_lineage_target_process_changed");
      }
      const login = await call("identity_login", "identity.login", { account_name: account, passphrase });
      need(login.status?.phase === "authenticated" && login.status.session_kind === "formal_device"
        && login.status.person_id === original.person_id && login.status.device_id === original.device_id && login.device_created === false,
      "internal_update.original_device_login_failed");
      const version = await call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
      need(version.release?.build_id === expected.buildId && samePath(version.program_root, active)
        && samePath(version.installation_root, paths.installation) && samePath(version.data_root, paths.data) && version.pending === null,
      "internal_update.updated_native_binding_mismatch");
      report.native_readback = { build_id: expected.buildId, same_person: true, same_device: true, device_created: false,
        program_root: version.program_root, data_root: version.data_root,
        scope: "Normal protected-store login and original native status only; no claimed Xingshi/notebook content read or OwnerValidation." };
      if (expected.a09LineageStep || expected.a09History) {
        need(isDeepStrictEqual(publicLineageOwner(login.status, account), report.lineage_identity), "internal_update.a09_lineage_owner_changed");
        report.native_readback.personal_workspace_id = login.status.personal_workspace_id;
      }
      if (expected.managedSource) {
        need(login.status.personal_workspace_id === report.managed_registration.workspace_id, "internal_update.managed_workspace_changed");
        report.native_readback = { ...report.native_readback, identity_count: initial.identity_count, new_managed_identity_reopened: true,
          original_identity_relogin_claimed: false, scope: "Only the newly registered source identity is reauthenticated; original owner continuity is historical evidence." };
        const owner = ownerContext(context);
        report.managed_notebook.after = await context.hooks.readManagedUpdateNotebook(owner);
        report.stage = "managed_notebook_cpu_speech"; await context.persistProgress();
        await context.hooks.runManagedNotebookCpuSpeech(owner);
      } else if (context.hooks.afterUpgrade) {
        report.owner_readback ??= {};
        report.owner_readback.after = validateOwnerReadbackResult(await context.hooks.afterUpgrade(ownerContext(context)), "after_upgrade");
      }
  });
  if (!expected.a09LineageStep) await observeStandardTaskReadOnce(context);
  return closeReadbackProbe(context);
}

export async function closeReadbackProbe(context, label = "updated-a02") {
  const { native, paths, report, check } = context;
  need(context.phase === "probe_login_and_readback_attempted" && context.peer && report.updated_process,
    "internal_update.updated_peer_missing");
  if (context.expected?.managedSource) need(report.managed_notebook?.after?.status === "passed"
    && report.installed_cpu_speech?.kind === "installed_managed_notebook_cpu_speech_acceptance" && report.installed_cpu_speech.status === "passed",
  "internal_update.managed_notebook_and_cpu_required");
  else if (context.hooks.afterUpgrade) need(report.owner_readback?.after?.status === "passed", "internal_update.owner_readback_required");
  await check("updater-launched-application-normal-exit-and-original-installer-completion", async () => {
      await native.normalExit(context.peer, paths.root, label, report.updated_process);
      report.probe_natural_exit = structuredClone(report.natural_exit);
      report.probe_exit_acknowledgement = structuredClone(report.exit_acknowledgement);
      need(report.probe_exit_acknowledgement.kind === "acknowledged" && report.probe_exit_acknowledgement.accepted === true,
        "internal_update.probe_exit_ack_unproven");
      context.peer = null;
      // Product commit, App exit, and the original installer's output completion are separate facts.
      report.installer_output_completion = await native.waitForOwnedCompletion(context.update, { timeoutMs: 30000 });
      requireOutputCompletion(report.installer_output_completion);
      if (report.installer_diagnostics?.supported) {
        const diagnostic = await context.installerDiagnostic?.observation;
        need(diagnostic?.status === "observed", "internal_update.installer_diagnostic_unproved");
        report.installer_diagnostics = { ...report.installer_diagnostics, status: "observed", observation: diagnostic };
      }
      if (report.commit_observation_settlement) {
        report.commit_observation_settlement.original_installer_natural_exit = structuredClone(context.update.row.exit);
        report.commit_observation_settlement.original_owned_output_complete = true;
        report.commit_observation_settlement.resolved_after_original_app_exit = true;
        if (report.failure?.code === "internal_update.observation_unknown") delete report.failure;
      }
      if (context.expected?.managedSource) {
        for (const name of ["original", "supplement", "settlement", "frozen_active_descriptor", "attempt_claim"])
          await pinnedManagedJson(paths.workspace, report.managed_source[name], report.counters);
        report.managed_source.historical_receipts_unchanged = true;
      }
  });
  context.phase = "completed"; report.status = "passed"; context.passphrase = undefined;
  await context.persistProgress(); return report;
}

export async function finalizeSession(context) {
  const { paths, report } = context;
  await Promise.all((context.installerObservations ?? []).map((observation) => observation.flushObserved()));
  if (report.status === "passed" && (context.installerObservations ?? []).some((observation) => observation.failures.length)) {
    report.status = "HOLD_failed_or_unknown_no_replay";
    report.failure = { code: "internal_update.installer_observation_write_failed" };
  }
  report.installer_observation_budgets = INSTALLER_OBSERVATION_BUDGETS;
  report.completed_at_utc = new Date().toISOString();
  report.duration_ms = Math.round(performance.now() - context.started);
  report.counters.native_calls = report.commands.length;
  report.counters.native_commands = Object.fromEntries([...new Set(report.commands.map((row) => row.command))]
    .map((command) => [command, report.commands.filter((row) => row.command === command).length]));
  await writeFile(resolve(paths.root, "receipt.json"), JSON.stringify(report, null, 2), { flag: "wx" });
  await context.persistProgress();
  console.log(JSON.stringify({ status: report.status, evidence: paths.root, failure: report.failure, duration_ms: report.duration_ms }));
  return report;
}

export async function closeUnstartedUpdateBaselineAfterFailure(context) {
  const { report, paths, peer, baselineOwned: owned, native } = context;
  if (report.failure_cleanup) return report.failure_cleanup;
  const cleanup = report.failure_cleanup = { status: "not_attempted", original_hold_preserved: report.status === "HOLD_failed_or_unknown_no_replay",
    forced_termination: false, replayed_business_actions: false };
  if (!cleanup.original_hold_preserved) { cleanup.reason = "original_failure_required"; return cleanup; }
  if (context.update || report.counters.original_update_attempts !== 0) {
    cleanup.reason = "update_started_or_unknown"; return cleanup;
  }
  if (!peer || !owned || peer.childRecord !== owned || !owned.child || owned.child.pid !== owned.row?.pid
    || !Number.isSafeInteger(owned.row.pid) || owned.row.pid <= 0
    || !samePath(owned.row.executable, resolve(context.expected.sourceProgramRoot ?? paths.installation, "yichen.exe"))
    || !samePath(owned.child.spawnfile, owned.row.executable) || owned.row.spawn_error) {
    cleanup.reason = "original_owned_baseline_not_proven"; return cleanup;
  }
  cleanup.pid = owned.row.pid;
  cleanup.executable = owned.row.executable;
  try {
    if (owned.row.exit) {
      need(owned.row.exit.code === 0 && owned.row.exit.signal === null, "internal_update.baseline_exit_not_normal");
      cleanup.exit_was_already_observed = true;
    } else {
      need(peer.exitRequested === false, "internal_update.failure_exit_already_attempted_no_replay");
      const auth = await context.call("identity_auth_status", "identity.auth_status", {});
      need(auth.phase === "authenticated" && auth.session_kind === "formal_device" && context.original
        && auth.person_id === context.original.person_id && auth.device_id === context.original.device_id,
      "internal_update.failure_cleanup_owner_mismatch");
      const version = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
      need(version.release?.build_id === context.expected.baselineBuildId && samePath(version.program_root, context.expected.sourceProgramRoot ?? paths.installation)
        && samePath(version.installation_root, paths.installation) && samePath(version.data_root, paths.data) && version.pending === null,
      "internal_update.failure_cleanup_installation_mismatch");
      cleanup.owner_and_installation_verified = true;
      await native.normalExit(peer, paths.root, "failed-before-update-baseline");
      cleanup.normal_exit_acknowledgement = structuredClone(peer.record.exit_acknowledgement);
      cleanup.natural_exit = structuredClone(peer.record.natural_exit);
    }
    cleanup.output_completion = await native.waitForOwnedCompletion(owned, { timeoutMs: 30000 });
    requireOutputCompletion(cleanup.output_completion);
    cleanup.status = "completed";
  } catch (error) {
    cleanup.status = "HOLD_cleanup_failed_or_unknown_no_replay";
    cleanup.failure = safeFailure(error);
  } finally {
    // connectOverCDP's close releases this verifier transport, not the host App.
    try {
      if (peer.browser.isConnected()) await waitBounded(peer.browser.close(), 30000);
      cleanup.cdp_disconnected = !peer.browser.isConnected();
      need(cleanup.cdp_disconnected, "internal_update.failure_cdp_disconnect_unproven");
    } catch (error) {
      cleanup.status = "HOLD_cleanup_failed_or_unknown_no_replay";
      cleanup.cdp_failure = safeFailure(error);
    }
  }
  return cleanup;
}

/** A failed actual update grants no further App/installer/seed action authority. */
export async function closeVerifierResourcesAfterFailure(context) {
  if (context.verifierCleanupPromise) return context.verifierCleanupPromise;
  const work = async () => {
    const { report } = context;
    const cleanup = report.verifier_resource_cleanup = { schema_version: 1, status: "not_attempted",
      original_hold_preserved: report.status === "HOLD_failed_or_unknown_no_replay", product_lifecycle_actions: 0,
      replayed_business_actions: false, cdp: [] };
    if (!cleanup.original_hold_preserved) { cleanup.reason = "original_hold_required"; return cleanup; }
    cleanup.status = "completed";
    try {
      if (typeof context.hooks?.closeOwnedVerificationResources === "function") {
        cleanup.owner_hook = await waitBounded(context.hooks.closeOwnedVerificationResources(context.ownerHookContext), 30000);
        need(["closed", "not_bound"].includes(cleanup.owner_hook?.status), "internal_update.verifier_provider_release_unproven");
      } else if (context.ownerHookContext?.ownerState) {
        fail("internal_update.verifier_provider_cleanup_unavailable");
      } else cleanup.owner_hook = { status: "not_bound" };
    } catch (error) { cleanup.status = "HOLD_cleanup_failed_or_unknown_no_replay"; cleanup.provider_failure = safeFailure(error); }
    const peers = new Set(context.verifierCdpPeers ?? []);
    if (context.peer && !peers.has(context.peer)) {
      cleanup.cdp.push({ status: "refused_not_owned" }); cleanup.status = "HOLD_cleanup_failed_or_unknown_no_replay";
    }
    for (const peer of peers) {
      const row = { status: "unknown" }; cleanup.cdp.push(row);
      try {
        need(typeof peer.browser?.isConnected === "function" && typeof peer.browser.close === "function",
          "internal_update.verifier_cdp_ownership_unknown");
        if (peer.browser.isConnected()) await waitBounded(peer.browser.close(), 30000);
        need(!peer.browser.isConnected(), "internal_update.failure_cdp_disconnect_unproven");
        row.status = "disconnected";
      } catch (error) { row.failure = safeFailure(error); cleanup.status = "HOLD_cleanup_failed_or_unknown_no_replay"; }
    }
    cleanup.installer_observation = context.update ? "passive_original_process_and_eof_only_not_business_progress" : "not_started";
    return cleanup;
  };
  context.verifierCleanupPromise = work();
  return context.verifierCleanupPromise;
}

export async function captureFailureUiOnce(context) {
  if (context.failureUiCapturePromise) return context.failureUiCapturePromise;
  const work = async () => {
    const { report, paths, peer } = context;
    const record = report.failure_ui = { status: "not_available", reason: "bound_webview_unavailable", screenshot_attempts: 0,
      business_verdict_changed: false, page_reloaded: false, lifecycle_actions: 0 };
    try {
      const baselineBound = peer?.childRecord && peer.childRecord === context.baselineOwned && !context.baselineOwned.row?.exit;
      const updated = report.updated_process;
      const updatedBound = Number.isSafeInteger(updated?.pid) && updated.pid > 0 && context.expected?.buildId
        && samePath(updated.executable, resolve(releaseSlot(paths.installation, context.expected.buildId, startupProtocol(context.expected)), "yichen.exe"));
      if (!peer || peer.record !== report || !context.verifierCdpPeers?.has(peer) || !(baselineBound || updatedBound)
        || !peer.page || peer.page.isClosed() || !peer.browser?.isConnected()) return record;
      record.status = "capturing"; delete record.reason;
      record.page = await waitBounded(peer.page.evaluate(() => ({
        origin: location.origin, path: location.pathname, title: document.title.slice(0, 160), hidden: document.hidden,
        roles: [...new Set([...document.querySelectorAll("[role]")].map(el => el.getAttribute("role")))].filter(role => /^[a-z-]{1,40}$/.test(role)).slice(0, 32),
        error_codes: [...document.querySelectorAll("[data-error-code]")].map(el => el.getAttribute("data-error-code"))
          .filter(code => /^[A-Za-z][A-Za-z0-9_.-]{0,119}$/.test(code)).slice(0, 32),
      })), 3000);
      const selector = "input, textarea, [contenteditable], .conversation-module, .messages, #messages, .xingshiRecordPreview";
      const mask = peer.page.frames().map(frame => frame.locator(selector));
      record.screenshot_attempts = 1;
      const png = await peer.page.screenshot({ type: "png", animations: "disabled", timeout: 5000, mask });
      await writeFile(resolve(paths.root, "failure-ui.png"), png, { flag: "wx" });
      record.status = "captured"; record.screenshot = "failure-ui.png";
      record.masked = "all inputs/editable content, conversation views and note previews across frames";
    } catch {
      record.status = "capture_failed"; record.reason = "ui_observation_unavailable_no_retry";
    } finally {
      try { await writeFile(resolve(paths.root, "failure-ui.json"), JSON.stringify(record, null, 2), { flag: "wx" }); }
      catch { record.receipt_write_failed = true; }
    }
    return record;
  };
  context.failureUiCapturePromise = work();
  return context.failureUiCapturePromise;
}

async function readObservedOwner(context) {
  need(context.peer && context.peer.record === context.report && context.verifierCdpPeers?.has(context.peer), "internal_update.readonly_peer_not_bound");
  const auth = await context.call("identity_auth_status", "identity.auth_status", {});
  need(auth.phase === "authenticated" && auth.session_kind === "formal_device" && context.original
    && auth.person_id === context.original.person_id && auth.device_id === context.original.device_id
    && /^[a-f0-9]{32}$/.test(auth.personal_workspace_id ?? ""), "internal_update.readonly_owner_changed");
  return auth;
}

export async function capturePublicCredentialRefsOnce(context) {
  if (context.publicCredentialCapturePromise) return context.publicCredentialCapturePromise;
  const work = async () => {
    const record = context.report.public_credential_refs = { kind: "upgrade_public_credential_ownership", status: "not_available", complete: false,
      entries: [], credential_values_read: false, business_writes_dispatched: 0 };
    try {
      const auth = await readObservedOwner(context);
      const version = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
      need(samePath(version.data_root, context.paths.data) && samePath(version.installation_root, context.paths.installation), "internal_update.readonly_roots_changed");
      record.binding = { person_id: auth.person_id, device_id: auth.device_id, personal_workspace_id: auth.personal_workspace_id,
        session_kind: auth.session_kind, data_root: version.data_root, installation_root: version.installation_root };
      const page = await invokeOwnerGovernance({ peer: context.peer, report: context.report, persist: () => context.persistProgress() },
        "settings_page", { dataset: "external_core_admins", limit: 100, offset: 0 }, { readonly: true, timeoutMs: 10_000 });
      need(Array.isArray(page?.records) && page.records.length <= 100 && page.offset === 0 && Number.isSafeInteger(page.total)
        && page.total >= page.records.length, "internal_update.public_credentials_page_invalid");
      for (const row of page.records) {
        if (row.credential_record_id === null || row.credential_record_id === undefined) continue;
        need(/^gcred[a-f0-9]{32}$/.test(row.credential_record_id) && Number.isSafeInteger(row.credential_revision) && row.credential_revision > 0,
          "internal_update.public_credentials_reference_invalid");
        record.entries.push({ credential_record_id: row.credential_record_id, credential_revision: row.credential_revision,
          protected_secret_ref: `beichengovernance.${row.credential_record_id}.${row.credential_revision}`,
          identity_person_id: row.identity_person_id, person_id: row.person_id,
          status: /^[a-z_]{1,40}$/.test(row.status ?? "") ? row.status : null,
          credential_state: /^[a-z_]{1,40}$/.test(row.credential_state ?? "") ? row.credential_state : null });
      }
      record.complete = page.records.length === page.total;
      record.status = record.complete ? "captured" : "page_incomplete_not_proven";
    } catch (error) { record.status = "observation_failed"; record.failure = safeFailure(error); }
    try { await context.persistProgress(); } catch { record.observation_persist_failed = true; }
    return record;
  };
  context.publicCredentialCapturePromise = work();
  return context.publicCredentialCapturePromise;
}

export async function observeStandardTaskReadOnce(context) {
  if (context.standardTaskReadPromise) return context.standardTaskReadPromise;
  const work = async () => {
    const record = context.report.standard_task_read = { status: "not_available", list_attempts: 0, get_attempts: 0,
      business_writes_dispatched: 0, business_verdict_changed: false, observed_phase: context.phase ?? null,
      observation_scope: context.peer?.childRecord && context.peer.childRecord === context.baselineOwned ? "baseline"
        : context.report.updated_process && context.phase === "probe_login_and_readback_attempted" ? "updated" : "unproven",
      upgrade_acceptance_claimed: false };
    try {
      const auth = await readObservedOwner(context), workspace_id = auth.personal_workspace_id;
      record.list_attempts = 1;
      const listed = await context.call("standard_task_list", "standard_task.list", { workspace_id,
        request: { schema_version: 1, provider_id: null, type_id: null, limit: 100 } });
      need(listed?.schema_version === 1 && Array.isArray(listed.tasks) && listed.tasks.length <= 100, "internal_update.standard_task_list_invalid");
      record.observed_tasks = listed.tasks.length;
      if (listed.tasks.length === 0) { record.status = "empty_not_proven"; return record; }
      const task = listed.tasks[0];
      need(task.schema_version === 1 && task.workspace_id === workspace_id && ID.test(task.provider_id ?? "")
        && ID.test(task.type_id ?? "") && typeof task.task_ref === "string" && task.task_ref.length > 0 && Buffer.byteLength(task.task_ref) <= 512,
        "internal_update.standard_task_reference_invalid");
      const reference = { schema_version: 1, provider_id: task.provider_id, type_id: task.type_id, task_ref: task.task_ref, owner_locator: task.owner_locator ?? null };
      record.get_attempts = 1;
      const got = await context.call("standard_task_get", "standard_task.get", { workspace_id, request: reference });
      need(got?.schema_version === 1 && got.workspace_id === workspace_id && got.provider_id === reference.provider_id
        && got.type_id === reference.type_id && got.task_ref === reference.task_ref && (got.owner_locator ?? null) === reference.owner_locator,
        "internal_update.standard_task_get_changed_reference");
      record.task = { provider_id: got.provider_id, type_id: got.type_id, reference_sha256: hashBytes(Buffer.from(JSON.stringify(reference))),
        state: /^[A-Za-z0-9_.:-]{1,128}$/.test(got.state ?? "") ? got.state : null };
      record.status = "passed_nonempty_read";
    } catch (error) { record.status = "observation_failed"; record.failure = safeFailure(error); }
    finally { try { await context.persistProgress(); } catch { record.observation_persist_failed = true; } }
    return record;
  };
  context.standardTaskReadPromise = work();
  return context.standardTaskReadPromise;
}

export function validateA09StagedTarget(target, workspace) {
  need(exactKeys(target, ["candidateRoot", "installer", "buildId", "manifestSha256", "installerSha256"])
    && ["candidateRoot", "installer"].every((name) => typeof target[name] === "string" && target[name].length > 0
      && inside(resolve(workspace, "build"), resolve(workspace, target[name])))
    && ["buildId", "manifestSha256", "installerSha256"].every((name) => typeof target[name] === "string" && HEX.test(target[name]))
    && !A09_LINEAGE.some(({ build }) => target.buildId === build), "internal_update.a09_staged_target_invalid");
  return structuredClone(target);
}

export async function prepareAndAwaitA09Target(workspace, source, stages) {
  need(exactKeys(source, ["freshReceipt", "freshReceiptSha256", "evidenceRoot"])
    && ["freshReceipt", "evidenceRoot"].every((key) => typeof source[key] === "string" && source[key].length > 0)
    && exactKeys(stages, ["beforeStep", "onSettled", "awaitTarget"])
    && Object.values(stages).every((callback) => typeof callback === "function"),
  "internal_update.a09_staged_arguments_invalid");
  return executeWithA09History(workspace, { ...source, startupProtocol: 2, baselineBuildId: A09_BUILD_ID,
    baselineManifestSha256: A09_MANIFEST_SHA256 }, {}, {}, stages);
}

async function executeWithA09History(workspace, expected, hooks, context, stages = null) {
  need(/^i:\\/i.test(resolve(workspace)) && a09Handoff(expected) && HEX.test(expected.freshReceiptSha256 ?? "")
    && !expected.a09History && !expected.a09LineageStep && !expected.managedSource && !expected.ownerHooks
    && !expected.sourceActivation && !expected.sourceProgramRoot && !expected.installationBaseBuildId && !expected.sourceDescriptorSha256
    && !hooks.beforeUpgrade && !hooks.afterUpgrade,
  "internal_update.a09_lineage_arguments_invalid");
  const counters = a09Counters(), fresh = await pinnedManagedJson(workspace,
    { path: expected.freshReceipt, sha256: expected.freshReceiptSha256 }, counters);
  const source = { ...expected, installation: fresh.value.installed_program };
  const paths = stages ? freshPathsFor(workspace, source) : pathsFor(workspace, source);
  await bindA09FreshEvidence(paths, fresh, counters);
  const lineageRoot = dirname(paths.fixtureRoot);
  need(![paths.fixtureRoot, resolve(lineageRoot, "a08"), resolve(lineageRoot, "a09")]
    .some((predecessor) => samePath(paths.root, predecessor) || inside(predecessor, paths.root)),
  "internal_update.a09_lineage_evidence_path_invalid");
  await ordinaryChain(paths.workspace, dirname(paths.root), counters);
  if (!stages) {
    await ordinaryChain(paths.workspace, paths.candidate, counters);
    await ordinaryChain(paths.workspace, dirname(paths.installer), counters);
    await ordinary(paths.installer, "file", counters);
  }
  need(await absent(paths.root) && await absent(paths.data) && await absent(resolve(paths.installation, "active-release.json"))
    && await absent(resolve(paths.installation, "releases")) && await absent(resolve(paths.installation, ".r")),
  "internal_update.a09_lineage_fresh_invalid");
  const explicitTemp = expected.lineageTemporaryRoot ?? context.temporaryRoot;
  const temp = explicitTemp ? resolve(workspace, explicitTemp) : resolve(lineageRoot, "temp");
  if (explicitTemp) {
    const profileTemp = process.env.LOCALAPPDATA ? resolve(process.env.LOCALAPPDATA, "Temp") : null;
    const owner = inside(resolve(workspace, ".validation"), temp) ? paths.workspace
      : profileTemp && /^c:\\/i.test(profileTemp) && inside(profileTemp, temp) ? profileTemp : null;
    need(owner && (context.temporaryRoot == null || samePath(context.temporaryRoot, temp)),
      "internal_update.a09_lineage_temporary_root_invalid");
    await ordinaryChain(owner, temp, counters);
  } else if (!stages) need(await absent(temp), "internal_update.a09_lineage_temporary_root_invalid");
  const claim = resolve(lineageRoot, "a09-lineage-attempt.claim.json");
  await writeFile(claim, JSON.stringify({ schema_version: 1, kind: "one_a09_legacy_lineage_attempt_not_result",
    fresh: fresh.reference, final_evidence_root: paths.root, automatic_reclaim_permitted: false }) + "\n", { flag: "wx" });
  if (!stages && !explicitTemp) await mkdir(temp);
  const stepTemp = async (label) => {
    if (!stages) return temp;
    await stages.beforeStep({ label, lineageRoot });
    const path = resolve(lineageRoot, `t${label.slice(-1)}`);
    await mkdir(path);
    return path;
  };
  let prior = null, auth = null;
  const steps = [];
  try {
    if (stages) await stages.onSettled({ label: "a07", references: { receipt: structuredClone(fresh.reference) } });
    for (let i = 1; i < A09_LINEAGE.length; i++) {
      const source = A09_LINEAGE[i - 1], target = A09_LINEAGE[i], stepPaths = a09StepPaths(paths, target);
      const authority = { step: target.label, prior, auth };
      const temporaryRoot = await stepTemp(target.label);
      const result = await execute(workspace, { a09LineageStep: target.label, freshReceipt: fresh.reference.path,
        freshReceiptSha256: fresh.reference.sha256, baselineBuildId: source.build, baselineManifestSha256: source.manifest,
        buildId: target.build, manifestSha256: target.manifest, installerSha256: target.installerSha, releaseRole: "update",
        candidateRoot: stepPaths.candidate, installer: stepPaths.installer, evidenceRoot: stepPaths.root }, {},
      { temporaryRoot, [A09_LINEAGE_AUTHORITY]: authority });
      auth = authority.auth;
      if (result.status !== "passed") return result;
      prior = await loadA09LineageStep(workspace, stepPaths, fresh.reference, null, counters, prior);
      steps.push(prior.references);
      if (stages) await stages.onSettled({ label: target.label, references: structuredClone(prior.references) });
    }
    const path = resolve(lineageRoot, "a09-managed-history.json");
    const bytes = Buffer.from(JSON.stringify({ schema_version: 1, kind: A09_HISTORY_KIND, status: "passed",
      fresh: fresh.reference, steps, owner: prior.owner }, null, 2) + "\n");
    await writeFile(path, bytes, { flag: "wx" });
    const history = { path, sha256: hashBytes(bytes) };
    // Only public pins cross the wait boundary; the original owner authority stays in this process.
    const target = stages ? await stages.awaitTarget({ history: structuredClone(history) }) : null;
    if (stages && target === null) return { status: "a09_settled_v2_not_run", history };
    const targetFields = stages ? validateA09StagedTarget(target, workspace) : {};
    context.temporaryRoot = await stepTemp("v2");
    context[A09_LINEAGE_AUTHORITY] = { history, auth };
    return await execute(workspace, { ...expected, ...targetFields, reproduceA09History: false, a09History: history }, hooks, context);
  } finally {
    delete context[A09_LINEAGE_AUTHORITY];
    context.passphrase = undefined;
    if (auth) auth.passphrase = undefined;
  }
}

export async function execute(workspace, expected, hooks = {}, context = {}) {
  if (expected.reproduceA09History === true) return executeWithA09History(workspace, expected, hooks, context);
  Object.assign(context, { workspace, expected, hooks });
  await prepareSession(context);
  try {
    await startAndRegisterBaseline(context);
    await seedOwners(context);
    await startUpdateAndCloseBaseline(context);
    await observeCommit(context);
    await readbackAndCloseProbe(context);
  } catch (error) {
    context.report.status = "HOLD_failed_or_unknown_no_replay";
    context.report.failure = safeFailure(error);
    context.report.retention = "Original failure evidence and Data are retained. Before any update, only the precisely owned authenticated baseline may exit normally. No identity/update replay, rollback, forced process stop, credential persistence or Data deletion.";
    process.exitCode = 1;
    await captureFailureUiOnce(context);
    await capturePublicCredentialRefsOnce(context);
    await observeStandardTaskReadOnce(context);
    await closeUnstartedUpdateBaselineAfterFailure(context);
    await closeVerifierResourcesAfterFailure(context);
  } finally {
    await finalizeSession(context);
  }
  return context.report;
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const workspace = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
  try { await execute(workspace, parseArguments(process.argv.slice(2))); }
  catch (error) { console.error(JSON.stringify(safeFailure(error))); process.exitCode = 1; }
}
