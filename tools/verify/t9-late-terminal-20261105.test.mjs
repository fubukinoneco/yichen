import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { dispatchLockedT9Exit, T9, T9_PROCESS, validateT9Before, validateT9Original, validateT9Terminal } from "./t9-late-terminal-20261105.mjs";

// Fixed, immutable synthetic test evidence only; these tests never connect to an App.
const workspace = resolve(dirname(fileURLToPath(import.meta.url)), "../.."), root = dirname(resolve(workspace, T9.original));
const load = async (name) => JSON.parse(await readFile(join(root, name), "utf8"));
const original = await load("receipt.json"), before = await load("owner-readback-before.json");
const responses = await load("owner-readback-before-owner-responses.json"), nativeBefore = await load("native-persistent-owners-before.json");
const lines = async (name) => (await readFile(join(root, name), "utf8")).trim().split(/\r?\n/).map(JSON.parse);
const nativeIntents = await lines("native-persistent-owner-intents.jsonl"), conversationIntents = await lines("owner-conversation-intents.jsonl");
const journal = JSON.parse(await readFile(original.attempt.journal_path, "utf8"));
const bundle = { preview: await load("backup/installer-preview.json"), locator: await load("backup/installer-result.started.json"),
  completion: await load("backup/installer-result.json"), journal,
  descriptor: JSON.parse(await readFile(join(original.installation, "active-release.json"), "utf8")),
  exit: await load("actual-a02-exe-update.process-exit.json"), output: await load("actual-a02-exe-update.output-completion.json"),
  diagnostic: await load("actual-a02-exe-update.installer-diagnostic-observation.json"),
  inventory_sha256: createHash("sha256").update(await readFile(join(dirname(original.attempt.journal_path), "backup-inventory.json"))).digest("hex") };

test("exact t9 late metadata binds the untouched HOLD, original before payload and real original terminal observations", () => {
  validateT9Original(original, workspace);
  validateT9Before(original, before, responses, nativeBefore, nativeIntents, conversationIntents);
  const result = validateT9Terminal(original, bundle, workspace);
  assert.deepEqual(result.original_installer_natural_exit, { code: 0, signal: null });
  assert.equal(result.installer_output_completion.complete, true);
  assert.equal(bundle.journal.program_only_validation.owner_contracts_unchanged, false);
  assert.equal(original.owner_readback.after, undefined);
});

test("t9 continuation cannot promote another failure, identity, source, target, retry or already-issued after/CPU", () => {
  for (const change of [
    (r) => { r.failure.code = "internal_update.owner_hook_failed"; },
    (r) => { r.status = "passed"; },
    (r) => { r.seals.candidate_manifest_sha256 = "f".repeat(64); },
    (r) => { r.seals.baseline_build = "f".repeat(64); },
    (r) => { r.synthetic_identity.person_id = "f".repeat(64); },
    (r) => { r.counters.business_retries = 1; },
    (r) => { r.counters.original_update_attempts = 2; },
    (r) => { r.owner_readback.after = { status: "passed" }; },
    (r) => { r.installed_cpu_speech = { attempts: [] }; },
    (r) => { r.data = "A:/formal/data"; },
  ]) { const value = structuredClone(original); change(value); assert.throws(() => validateT9Original(value, workspace)); }
});

test("original saved owner payload and original operation identities cannot be reconstructed or replaced", () => {
  const changed = structuredClone(responses); changed.responses.saved_user_configuration.persona.persona.ai_name = "changed";
  assert.throws(() => validateT9Before(original, before, changed, nativeBefore, nativeIntents, conversationIntents), /before_payload_changed/);
  const changedOwner = structuredClone(nativeBefore); changedOwner.identity.device_id = "f".repeat(32);
  assert.throws(() => validateT9Before(original, before, responses, changedOwner, nativeIntents, conversationIntents));
  assert.throws(() => validateT9Before(original, before, responses, nativeBefore, nativeIntents,
    [...conversationIntents, { phase: "readback", stage: "send_dispatch_attempted" }]), /after_attempt/);
});

test("late commit metadata still rejects wrong session, catalog scope, Data gate, incomplete EOF or failed original business exit", () => {
  for (const change of [
    (b) => { b.completion.session_id = "f".repeat(64); },
    (b) => { b.journal.program_only_validation.data_snapshot_unchanged = false; },
    (b) => { b.journal.program_only_validation.owner_contracts_unchanged = true; },
    (b) => { b.journal.program_only_validation.scope = "whole_release_program_only_no_data_migration"; },
    (b) => { b.descriptor.active_build_id = T9.source_build; },
    (b) => { b.inventory_sha256 = "f".repeat(64); },
    (b) => { b.exit.pid++; },
    (b) => { b.output.facts.stdout.writer_finish = false; },
    (b) => { b.diagnostic.facts.diagnostic.business_exit = 1; },
  ]) { const value = structuredClone(bundle); change(value); assert.throws(() => validateT9Terminal(original, value, workspace)); }
});

const lockedAuth = () => ({ phase: "locked", identity_count: 1, default_identity: { person_id: T9.person_id },
  identities: [{ person_id: T9.person_id, package_path: join(workspace, ".validation/base4/installed-baseline/data/identities", T9.person_id, "formal.yid") }] });

test("locked original normal exit delegates only the exact original PID/start/path once to the standard observer and exit", async () => {
  const peer = { exitRequested: false }, report = { normal_exit_dispatches: 0 }; let claims = 0, exits = 0;
  const options = { claim: async () => { claims++; }, nativeApi: { normalExit: async (p, evidence, label, observed, beforeConfirm) => {
    assert.equal(p, peer); assert.equal(evidence, "inert-test-evidence"); assert.equal(label, "t9-locked-original");
    assert.deepEqual(observed, T9_PROCESS); assert.equal(observed.pid, 38048); assert.equal(observed.creation_ticks_utc, "639294072181629117");
    await beforeConfirm(); exits++; peer.exitRequested = true;
    report.natural_exit = { status: "exited", natural_exit_code: 0, timed_out: false };
    report.exit_acknowledgement = { kind: "acknowledged", accepted: true };
  } } };
  await dispatchLockedT9Exit(peer, lockedAuth(), report, "inert-test-evidence", options);
  assert.equal(claims, 1); assert.equal(exits, 1); assert.equal(report.normal_exit_dispatches, 1);
  await assert.rejects(dispatchLockedT9Exit(peer, lockedAuth(), report, "inert-test-evidence", options), /already_attempted_no_replay/);
  assert.equal(exits, 1);
});

test("locked original identity drift, claim refusal and unknown exit never dispatch a retry or fallback", async () => {
  for (const mode of ["person", "package", "count", "claim", "unknown"]) {
    const peer = { exitRequested: false }, report = { normal_exit_dispatches: 0 }, auth = lockedAuth(); let claims = 0, exits = 0;
    if (mode === "person") auth.default_identity.person_id = "f".repeat(64);
    if (mode === "package") auth.identities[0].package_path = "A:/formal/data/identities/formal.yid";
    if (mode === "count") auth.identity_count = 2;
    const options = { claim: async () => { claims++; if (mode === "claim") throw new Error("test.claim_refused"); },
      nativeApi: { normalExit: async () => { exits++; throw new Error("test.unknown_exit"); } } };
    await assert.rejects(dispatchLockedT9Exit(peer, auth, report, "inert-test-evidence", options));
    assert.equal(exits, mode === "unknown" ? 1 : 0); assert.equal(claims, ["claim", "unknown"].includes(mode) ? 1 : 0);
    if (mode === "unknown") {
      await assert.rejects(dispatchLockedT9Exit(peer, auth, report, "inert-test-evidence", options), /already_attempted_no_replay/);
      assert.equal(exits, 1);
    }
  }
});
