import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdir, rm, symlink, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const run = promisify(execFile);
const script = resolve("tools/verify/cleanup-isolated-test-credentials.ps1");
const windows = process.platform === "win32";

async function syntheticDevice(root, peer, deviceName = `Test Device ${peer}`) {
  const person = randomBytes(32).toString("hex");
  const device = randomBytes(16).toString("hex");
  const folder = resolve(root, peer, "identities", person);
  await mkdir(folder, { recursive: true });
  const license = Buffer.from(JSON.stringify({ claims: { person_id: person, device_id: device, device_name: deviceName } })).toString("base64url");
  await writeFile(resolve(folder, "current.ydevice"), JSON.stringify({ registration_version: 1, secret_reference: `device.${device}`, license }));
  return { peer, person, device, folder };
}

async function fixture(t, deviceName = "Test Device A") {
  const root = resolve("runtime_state", `packaged-two-peer-${Date.now()}-${randomBytes(4).toString("hex")}`);
  const device = await syntheticDevice(root, "A", deviceName);
  await writeFile(resolve(root, "report.json"), JSON.stringify({ root }));
  t.after(() => rm(root, { recursive: true, force: true }));
  return { root, ...device };
}

function governanceEntry({ peer, person, device }) {
  const principal = createHash("sha256").update("yichen.native-device-principal.v1\0")
    .update(person).update("\0").update(device).digest("hex");
  return { peer, owner_person_id: person, device_id: device, native_principal_id: principal,
    voter_person_id: `PID_${"0".repeat(26)}`, credential_record_id: `gcred${randomBytes(16).toString("hex")}`, credential_revision: 1 };
}

function governanceManifest(fixture, entries = [governanceEntry(fixture)]) {
  return { schema_version: 1, source: "governance_settings_page.external_core_admins", source_root: fixture.root, entries };
}

function writeManifest({ root }, manifest) {
  return writeFile(resolve(root, "report.json"), JSON.stringify({ root, test_credential_manifest: manifest }));
}

function dryRun(root) {
  return run("pwsh", ["-NoProfile", "-File", script, "-RunRoot", root], { windowsHide: true, timeout: 30_000 });
}

test("dry-run validates synthetic device metadata without reading or deleting secrets", { skip: !windows }, async (t) => {
  const { root } = await fixture(t);
  const result = JSON.parse((await dryRun(root)).stdout);
  assert.equal(result.apply, false);
  assert.equal(result.candidate_count, 1);
  assert.equal(result.governance_candidate_count, 0, "Legacy reports do not authorize guessing a governance reference");
  assert.equal(result.deleted_count, 0);
});

test("non-test device names are never cleanup candidates", { skip: !windows }, async (t) => {
  const { root } = await fixture(t, "Personal Device");
  await assert.rejects(dryRun(root), /Not an automation-owned synthetic device/);
});

test("roots outside the isolated runtime namespace are rejected", { skip: !windows }, async () => {
  await assert.rejects(dryRun(resolve("data")), /Only explicitly named isolated/);
});

test("junction roots cannot redirect cleanup into other data", { skip: !windows }, async (t) => {
  const { root: target } = await fixture(t);
  const root = resolve("runtime_state", `packaged-two-peer-${Date.now()}-${randomBytes(4).toString("hex")}`);
  await symlink(target, root, "junction");
  t.after(() => rm(root, { force: true }));
  await assert.rejects(dryRun(root), /Reparse points are not accepted/);
});

test("test server grants bind both the member and application selectors", { skip: !windows }, async (t) => {
  const { root, person, folder } = await fixture(t);
  await mkdir(resolve(folder, "interconnect"));
  await writeFile(resolve(folder, "interconnect/workspaces-a.json"), JSON.stringify({
    schema_version: 1, owner_person_id: person, connections: [{ kind: "server", workspace_id: randomBytes(16).toString("hex"),
      application_id: randomBytes(16).toString("hex"), member_card: { claims: { member_id: randomBytes(16).toString("hex") } } }],
  }));
  const result = JSON.parse((await dryRun(root)).stdout);
  assert.equal(result.candidate_count, 3);
  assert.equal(result.deleted_count, 0);
});

test("TLS metadata for a different device is rejected before cleanup", { skip: !windows }, async (t) => {
  const { root, person, folder } = await fixture(t);
  await mkdir(resolve(folder, "interconnect"));
  await writeFile(resolve(folder, "interconnect/personal-tls.json"), JSON.stringify({ schema_version: 1,
    owner_person_id: person, device_id: randomBytes(16).toString("hex"), certificate_der_base64: Buffer.from("fake certificate").toString("base64url"),
    protected_secret_ref: "interconnecttls.invalid",
  }));
  await assert.rejects(dryRun(root), /Unexpected test TLS metadata/);
});

test("public governance metadata binds the exact native principal and observed revision", { skip: !windows }, async (t) => {
  const state = await fixture(t);
  const manifest = governanceManifest(state);
  manifest.entries[0].credential_revision = 7;
  await writeManifest(state, manifest);
  const result = JSON.parse((await dryRun(state.root)).stdout);
  assert.equal(result.apply, false);
  assert.equal(result.candidate_count, 2, "Only the device and one observed governance revision are candidates");
  assert.equal(result.governance_candidate_count, 1);
  assert.equal(result.deleted_count, 0);
  assert.equal(result.already_missing_count, 0);
});

test("two peers keep separate device and governance ownership", { skip: !windows }, async (t) => {
  const a = await fixture(t);
  const b = await syntheticDevice(a.root, "B");
  await writeManifest(a, governanceManifest(a, [governanceEntry(a), governanceEntry(b)]));
  const result = JSON.parse((await dryRun(a.root)).stdout);
  assert.equal(result.candidate_count, 4);
  assert.equal(result.governance_candidate_count, 2);
  assert.equal(result.deleted_count, 0);
});

test("retained resume-source manifests cannot authorize a different run root", { skip: !windows }, async (t) => {
  const retained = await fixture(t);
  const current = await fixture(t);
  await writeManifest(current, governanceManifest(retained));
  await assert.rejects(dryRun(current.root), /Unexpected test governance credential manifest/);
});

test("malformed or foreign governance records fail the whole metadata preflight", { skip: !windows }, async (t) => {
  const state = await fixture(t);
  const cases = [
    { name: "wrong owner", mutate: (manifest) => { manifest.entries[0].owner_person_id = "0".repeat(64); }, error: /Unmatched test governance credential metadata/ },
    { name: "wrong device", mutate: (manifest) => { manifest.entries[0].device_id = "0".repeat(32); }, error: /Unmatched test governance credential metadata/ },
    { name: "wrong native principal", mutate: (manifest) => { manifest.entries[0].native_principal_id = "0".repeat(64); }, error: /Test governance credential owner binding failed/ },
    { name: "unmatched peer", mutate: (manifest) => { manifest.entries[0].peer = "B"; }, error: /Unmatched test governance credential metadata/ },
    { name: "duplicate peer", mutate: (manifest) => { manifest.entries.push({ ...manifest.entries[0] }); }, error: /Unexpected test governance credential metadata/ },
    { name: "receipt signer is never a credential id", mutate: (manifest) => { manifest.entries[0].credential_record_id = "beichen.governance.receiptsigner.v1"; }, error: /Unexpected test governance credential metadata/ },
    { name: "arbitrary target fields are rejected", mutate: (manifest) => { manifest.entries[0].protected_secret_ref = "beichen.governance.receiptsigner.v1"; }, error: /Unexpected test governance credential metadata/ },
    { name: "noncanonical credential id", mutate: (manifest) => { manifest.entries[0].credential_record_id = `gcred${"A".repeat(32)}`; }, error: /Unexpected test governance credential metadata/ },
    { name: "invalid voter id", mutate: (manifest) => { manifest.entries[0].voter_person_id = state.person; }, error: /Unexpected test governance credential metadata/ },
    { name: "zero revision", mutate: (manifest) => { manifest.entries[0].credential_revision = 0; }, error: /Unexpected test governance credential metadata/ },
    { name: "fractional revision", mutate: (manifest) => { manifest.entries[0].credential_revision = 1.5; }, error: /Unexpected test governance credential metadata/ },
    { name: "string revision", mutate: (manifest) => { manifest.entries[0].credential_revision = "1"; }, error: /Unexpected test governance credential metadata/ },
    { name: "unsafe revision", mutate: (manifest) => { manifest.entries[0].credential_revision = 9007199254740992; }, error: /Unexpected test governance credential metadata/ },
    { name: "wrong metadata source", mutate: (manifest) => { manifest.source = "governance_credential_status"; }, error: /Unexpected test governance credential manifest/ },
    { name: "unknown schema", mutate: (manifest) => { manifest.schema_version = 2; }, error: /Unexpected test governance credential manifest/ },
    { name: "empty manifest", mutate: (manifest) => { manifest.entries = []; }, error: /Unexpected test governance credential manifest/ },
  ];
  for (const { name, mutate, error } of cases) {
    await t.test(name, async () => {
      const manifest = governanceManifest(state);
      mutate(manifest);
      await writeManifest(state, manifest);
      await assert.rejects(dryRun(state.root), error);
    });
  }
});

test("one governance reference cannot be claimed by different test peers", { skip: !windows }, async (t) => {
  const a = await fixture(t);
  const b = await syntheticDevice(a.root, "B");
  const first = governanceEntry(a);
  const second = { ...governanceEntry(b), credential_record_id: first.credential_record_id };
  await writeManifest(a, governanceManifest(a, [first, second]));
  await assert.rejects(dryRun(a.root), /Duplicate test governance credential reference/);
});
