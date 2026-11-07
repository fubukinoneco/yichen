import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { EventEmitter, once } from "node:events";
import { mkdtemp, readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { PassThrough } from "node:stream";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { BUDGET, BASE_URL, MODEL_ID, channelDraft, consumeNativePreviewImage, description, ownedEnvironment, parseArguments,
  providerSummary, voiceCatalogFacts, redactChunk, redactingWriter, runStage, originalTracePage } from "./isolated-live-acceptance-20261104.mjs";
import { observeOwnedChild, waitForOwnedCompletion } from "./native-session.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));

test("ordinary status needs no private voice config and local reopen is not offered or dispatched", async () => {
  const documented = description();
  assert.equal(documented.stages.includes("reopen"), false);
  assert.equal(documented.stages.includes("reopen-followup"), false);
  const context = { report: { status: "HOLD", stages: [], tasks: [] }, unknown: true, ownerHold: true, paidHold: false,
    configured: false, secrets: new Set(), persist: async () => {} };
  for (const stage of ["reopen", "reopen-followup"]) {
    await assert.rejects(runStage(context, { stage }), /stdin_command_fields_invalid/);
  }
  assert.deepEqual(context.report.stages, []);
  const result = await runStage(context, { stage: "status" }, { privateVoiceEnv: { YICHEN_VOICE_TEST_CONFIG: "invalid.json" } });
  assert.equal(result.outcome, "succeeded");
  assert.equal(result.result.unknown_submission, true);
  assert.equal(result.result.owner_hold, true);
});

test("voice catalog observation distinguishes missing evidence and exposes no voice paths or references", () => {
  const channel = { channel_id: "gpt_sovits_minimal", local_voice_catalog: [
    { voice_id: "official-base", reference: { text: "private-reference" }, path: "private-path" },
  ] };
  assert.deepEqual(voiceCatalogFacts([channel]), { status: "observed", voice_count: 1,
    official_base_present: true, licenses_entry_present: false, inference_tested: false });
  assert.deepEqual(voiceCatalogFacts([]), { status: "not_exposed", inference_tested: false });
  assert.equal(voiceCatalogFacts([{ ...channel, local_voice_catalog: [{ voice_id: "licenses" }] }]).licenses_entry_present, true);
  assert.throws(() => voiceCatalogFacts([channel, channel]), /voice_channel_ambiguous/);
  assert.throws(() => voiceCatalogFacts([{ ...channel, local_voice_catalog: [{}] }]), /voice_catalog_shape_invalid/);
});

test("image-specific reopen cannot start without this run's accepted image", async () => {
  const context = { report: { status: "ready", stages: [], tasks: [] }, secrets: new Set(), persist: async () => {} };
  const result = await runStage(context, { stage: "image-reopen" });
  assert.equal(result.outcome, "failed");
  assert.equal(result.code, "isolated_live.published_image_required_for_reopen");
  assert.equal(context.report.app_reopen, undefined);
});

const previewUrl = "http://yichen-attachment.localhost/preview-fixture";
const previewBytes = Buffer.from("synthetic observed image body");
const previewSource = { sha256: createHash("sha256").update(previewBytes).digest("hex"), byte_length: previewBytes.length };

function imageNetworkFixture({ url = previewUrl, repeat = false, bytes = previewBytes, bodyUnavailable = false } = {}) {
  const page = new EventEmitter(), frame = {}, loads = [];
  let bodyReads = 0;
  page.mainFrame = () => frame;
  page.waitForResponse = (predicate, { timeout }) => new Promise((done, reject) => {
    const receive = value => {
      if (!predicate(value)) return;
      clearTimeout(timer); page.off("response", receive); done(value);
    };
    const timer = setTimeout(() => { page.off("response", receive); reject(Error("not observed")); }, timeout);
    page.on("response", receive);
  });
  class FixtureImage {
    set src(value) {
      loads.push(value);
      const request = { url: () => value, method: () => "GET", resourceType: () => "image", frame: () => frame,
        redirectedFrom: () => null, redirectedTo: () => null };
      page.emit("request", request);
      if (repeat) page.emit("request", { ...request });
      page.emit("response", { url: () => url, request: () => request, status: () => 200, headers: () => ({ "content-type": "image/png" }),
        body: async () => { bodyReads++; if (bodyUnavailable) throw Error("body unavailable"); return bytes; } });
    }
    get naturalWidth() { return 128; }
    get naturalHeight() { return 96; }
    async decode() {}
  }
  page.evaluate = (fn, input) => runInNewContext(`(${fn.toString()})(input)`, { Image: FixtureImage, input, setTimeout, clearTimeout });
  return { page, loads, bodyReads: () => bodyReads };
}

test("native image consumption uses one Image src and hashes its exact GET response without a page fetch", async () => {
  const f = imageNetworkFixture();
  assert.deepEqual(await consumeNativePreviewImage(f.page, previewUrl, previewSource, 50),
    { ...previewSource, natural_width: 128, natural_height: 96 });
  assert.deepEqual(f.loads, [previewUrl]);
  assert.equal(f.bodyReads(), 1);
  assert.equal(f.page.listenerCount("request"), 0);
});

test("native image consumption rejects an unapproved URL, wrong response URL or duplicate request", async () => {
  const f = imageNetworkFixture();
  await assert.rejects(consumeNativePreviewImage(f.page, `${previewUrl}?foreign`, previewSource, 20), /image_url_invalid/);
  assert.deepEqual(f.loads, []);
  const wrong = imageNetworkFixture({ url: `${previewUrl}-wrong` });
  await assert.rejects(consumeNativePreviewImage(wrong.page, previewUrl, previewSource, 20), /response_unobserved/);
  assert.equal(wrong.bodyReads(), 0);
  const duplicate = imageNetworkFixture({ repeat: true });
  await assert.rejects(consumeNativePreviewImage(duplicate.page, previewUrl, previewSource, 20), /request_unbound/);
  assert.equal(duplicate.bodyReads(), 0);
});

test("native image consumption does not infer bytes from decode or response headers", async () => {
  const missing = imageNetworkFixture({ bodyUnavailable: true });
  await assert.rejects(consumeNativePreviewImage(missing.page, previewUrl, previewSource, 20), /body_unavailable/);
  const changed = imageNetworkFixture({ bytes: Buffer.alloc(previewBytes.length, 42) });
  await assert.rejects(consumeNativePreviewImage(changed.page, previewUrl, previewSource, 20), /bytes_changed/);
  assert.equal(changed.bodyReads(), 1);
});

test("trace reads the native page envelope and refuses a different run or unredacted payload", () => {
  const value = { schema_version: 1, lookup_status: "found", category: "tools", flow: "message", run_id: "run_owned",
    page: { category: "tools", private_payloads: "not_exported", records: [], next_cursor: null, coverage: { complete: true } } };
  assert.equal(originalTracePage(value, "tools", "run_owned"), value.page);
  for (const changed of [{ ...value, run_id: "run_other" }, { ...value, flow: "other" },
    { ...value, page: { ...value.page, private_payloads: "included" } }, value.page]) {
    assert.throws(() => originalTracePage(changed, "tools", "run_owned"), /trace_metadata_contract_invalid/);
  }
});

test("execution requires explicit packaged candidate and a fresh isolated-area path", () => {
  const args = ["--preflight-only", "--executable", join(workspace, "build/yichen-test-20261104-a01/yichen.exe"),
    "--python", "C:/ProgramData/anaconda3/python.exe", "--run-root", join(workspace, ".validation/beichen-live-20261104-offline")];
  const parsed = parseArguments(args);
  assert.equal(parsed.execute, false);
  assert.equal(parsed.installation, join(workspace, "build/yichen-test-20261104-a01"));
  assert.throws(() => parseArguments(args.slice(1)), /explicit_mode_required/);
  assert.throws(() => parseArguments([...args, "--execute-live"]), /explicit_mode_required/);
  assert.throws(() => parseArguments([...args.slice(0, -1), join(workspace, "Data")]), /new_validation_root_required/);
  assert.throws(() => parseArguments(["--execute-live", "--api-key", "not-allowed"]), /argument_invalid/);
  assert.equal(description().paid_operations_automatic_on_start, 0);
  assert.equal(BUDGET.estimate_is_provider_spending_cap, false);
});

test("secret redaction works for every two-chunk boundary and overlapping keys", () => {
  const secret = "synthetic-secret-20261104", source = Buffer.from(`before ${secret} middle ${secret} after`);
  for (let boundary = 0; boundary <= source.length; boundary++) {
    const first = redactChunk(Buffer.alloc(0), source.subarray(0, boundary), new Set([secret]));
    const second = redactChunk(first.pending, source.subarray(boundary), new Set([secret]));
    const final = redactChunk(second.pending, Buffer.alloc(0), new Set([secret]), true);
    assert.equal(Buffer.concat([first.output, second.output, final.output]).toString(), "before [REDACTED] middle [REDACTED] after");
    assert.equal(final.pending.length, 0);
  }
  const overlapping = redactChunk(Buffer.alloc(0), Buffer.from("abcd-abcdefgh"), new Set(["abcd", "abcdefgh"]), true);
  assert.equal(overlapping.output.toString(), "[REDACTED]-[REDACTED]");
});

test("writer finish and close include the completed redacted file, with real error preservation", async () => {
  const directory = await mkdtemp(join(workspace, ".validation/isolated-driver-offline-"));
  const path = join(directory, "sanitized.log"), secret = "synthetic-only-key";
  const writer = redactingWriter(path, { flags: "wx" }, new Set([secret]));
  const closed = once(writer, "close"); let finished = false;
  writer.once("finish", () => { finished = true; });
  writer.write("native_code=beichen.operation_busy synthetic-"); writer.write("only-key"); writer.end(" tail");
  await closed;
  assert.equal(finished, true);
  assert.equal(await readFile(path, "utf8"), "native_code=beichen.operation_busy [REDACTED] tail");
  const broken = redactingWriter(join(directory, "absent", "out.log"), { flags: "wx" }, new Set([secret]));
  const observed = new Promise((done) => { let code; broken.once("error", (error) => { code = error.code; }); broken.once("close", () => done(code)); });
  broken.end(secret);
  assert.equal(await observed, "ENOENT");
});

test("redacting writer preserves the existing owned-child completion contract", async () => {
  const directory = await mkdtemp(join(workspace, ".validation/isolated-driver-observer-offline-"));
  const child = new EventEmitter(); child.pid = 12001; child.stdout = new PassThrough(); child.stderr = new PassThrough();
  const secret = "synthetic-owned-child-secret";
  const owned = observeOwnedChild(child, "offline-fixture-not-a-process", directory, "fixture", {
    createWriter: (path, options) => redactingWriter(path, options, new Set([secret])),
  });
  child.stdout.end(`stdout ${secret}`); child.stderr.end("error_code=beichen.operation_busy");
  child.emit("exit", 0, null); child.emit("close", 0, null);
  const completion = await waitForOwnedCompletion(owned, { timeoutMs: 2000 });
  assert.equal(completion.complete, true); assert.deepEqual(completion.missing_facts, []);
  assert.equal(completion.stdout.bytes_observed, Buffer.byteLength(`stdout ${secret}`));
  assert.equal(await readFile(join(directory, "fixture.stdout.log"), "utf8"), "stdout [REDACTED]");
});

test("only fixed coding route is drafted and provider projection has no credential tails or values", () => {
  const channel = channelDraft(); assert.equal(channel.base_url, BASE_URL); assert.ok(BASE_URL.endsWith("/api/coding/v3"));
  assert.equal(channel.models[0].model_id, MODEL_ID); assert.equal(channel.models[0].provider_model, MODEL_ID);
  assert.equal(channel.max_concurrent, 1); assert.equal(channel.options.api_variant, "openai_chat_completions");
  assert.equal("api_key" in channel, false);
  const projected = providerSummary({ schema_version: "2.0", catalog_revision: 2, catalog_sha256: "a".repeat(64),
    channels: [{ channel, credential: { credential_present: true, generation: 1, credential_value: "must-never-leak", masked_tail: "last-four" }, routable: true }] });
  assert.equal(projected.channels[0].credential_present, true);
  assert.equal(JSON.stringify(projected).includes("must-never-leak"), false);
  assert.equal(JSON.stringify(projected).includes("last-four"), false);
});

test("child environment drops inherited provider credentials, test switches and auth bypasses", () => {
  const paths = { data: resolve(workspace, ".validation/offline/data"), profile: resolve(workspace, ".validation/offline/webview"), temp: resolve(workspace, ".validation/offline/temp") };
  const env = ownedEnvironment(paths, 17777, { SystemRoot: "C:/Windows", PATH: "safe-path", OPENAI_API_KEY: "forbidden",
    YICHEN_TEST_VOLC_CHANNEL_CONFIG: "forbidden", YICHEN_AUTH_BYPASS: "1", YICHEN_DEV_SIDECAR: "forbidden" });
  assert.equal(env.SystemRoot, "C:/Windows"); assert.equal(env.PATH, "safe-path");
  assert.equal(env.OPENAI_API_KEY, undefined); assert.equal(env.YICHEN_AUTH_BYPASS, undefined);
  assert.equal(env.YICHEN_TEST_VOLC_CHANNEL_CONFIG, undefined); assert.equal(env.YICHEN_DEV_SIDECAR, undefined);
  assert.equal(env.YICHEN_DATA_ROOT, paths.data);
});

test("unknown state and one-shot paid guards cannot dispatch a second provider operation", async () => {
  let calls = 0;
  const context = { report: { stages: [], tasks: [], identity: { session_kind: "formal_device" } }, secrets: new Set(),
    persist: async () => {}, configured: true, unknown: true, paidHold: false, probeAttempted: false,
    call: async () => { calls++; } };
  const held = await runStage(context, { stage: "probe" }); assert.equal(held.outcome, "failed"); assert.equal(calls, 0);
  context.unknown = false; context.ownerHold = true;
  const ownerHeld = await runStage(context, { stage: "probe" }); assert.equal(ownerHeld.outcome, "failed"); assert.equal(calls, 0);
  context.ownerHold = false;
  context.unknown = false; context.probeAttempted = true;
  const repeated = await runStage(context, { stage: "probe" }); assert.equal(repeated.outcome, "failed"); assert.equal(calls, 0);
  const configureCommand = { stage: "configure", api_key: "not-a-real-secret" }; context.configureAttempted = true;
  await runStage(context, configureCommand);
  assert.equal("api_key" in configureCommand, false);
  assert.equal(JSON.stringify(context.report).includes("not-a-real-secret"), false);
});

function ownerDocumentFixture() {
  const identity = { person_id: "a".repeat(64), device_id: "b".repeat(32), personal_workspace_id: "c".repeat(32), session_kind: "formal_device" };
  const root = join(workspace, ".validation/beichen-live-20261104-document-test"), installation = join(workspace, "build/test12");
  const effects = { reloads: 0, attached: 0, authReads: 0, pages: 0 };
  const context = { report: { identity, stages: [], tasks: [], commands: [] }, secrets: new Set(), closed: false, unknown: false,
    ownerHold: false, owned: { row: { pid: 123 } }, paths: { root, data: join(root, "data"), installation }, persist: async () => {} };
  context.call = async (name, command, payload, options) => {
    assert.equal(options.readonly, true);
    if (command === "identity.auth_status") { effects.authReads++; return { ...identity, phase: "authenticated" }; }
    assert.equal(command, "desktop.version_maintenance"); assert.deepEqual(payload, { operation: "status" });
    return { data_root: context.paths.data, program_root: installation };
  };
  context.peer = { page: {
    reload: async options => { effects.reloads++; assert.deepEqual(options, { waitUntil: "domcontentloaded", timeout: 30000 }); },
    getByRole: (role, options) => { assert.equal(role, "navigation"); assert.deepEqual(options, { name: "当前工作区工具栏", exact: true });
      return { waitFor: async options => { effects.attached++; assert.deepEqual(options, { state: "attached", timeout: 90000 }); } }; },
    evaluate: async (_fn, { command, payload }) => {
      assert.equal(command, "governance_settings_page"); assert.equal(payload.dataset, "external_core_admins"); effects.pages++;
      return { result: { records: [{ credential_record_id: `gcred${"d".repeat(32)}`, credential_revision: 1,
        identity_person_id: "public-principal", person_id: "public-person", status: "active", credential_state: "ready",
        password: "PRIVATE-NOT-EXPORTED", other_content: "PRIVATE-NOT-EXPORTED" }], total: 1, offset: 0 } };
    },
  } };
  return { context, effects };
}

test("explicit document sync reloads only the original frontend and rechecks its existing owner", async () => {
  assert.ok(description().stages.includes("document-sync"));
  const f = ownerDocumentFixture();
  const result = await runStage(f.context, { stage: "document-sync" });
  assert.equal(result.outcome, "succeeded"); assert.equal(result.result.phase, "original_identity_desktop_attached");
  assert.deepEqual(f.effects, { reloads: 1, attached: 1, authReads: 2, pages: 0 });
  assert.equal(result.result.app_restarts, 0); assert.equal(result.result.identity_mutations, 0);
  assert.equal(result.result.visual_render_claimed, false);
  assert.equal((await runStage(f.context, { stage: "document-sync" })).outcome, "failed");
  assert.equal(f.effects.reloads, 1);
});

test("document sync refuses unknown, held and unsettled work without reloading", async () => {
  for (const changed of ["unknown", "ownerHold", "unsettled"]) {
    const f = ownerDocumentFixture();
    if (changed === "unsettled") f.context.report.tasks = [{ stage: "accepted" }]; else f.context[changed] = true;
    assert.equal((await runStage(f.context, { stage: "document-sync" })).outcome, "failed");
    assert.equal(f.effects.reloads, 0); assert.equal(f.effects.authReads, 0);
  }
});

test("public key capture is a bounded read-only projection available during a business hold", async () => {
  assert.ok(description().stages.includes("public-keys"));
  const f = ownerDocumentFixture(); f.context.ownerHold = true;
  const result = await runStage(f.context, { stage: "public-keys" });
  assert.equal(result.outcome, "succeeded"); assert.equal(result.result.complete, true); assert.equal(result.result.references, 1);
  const recorded = f.context.report.public_credential_refs;
  assert.equal(recorded.complete, true); assert.equal(recorded.credential_values_read, false);
  assert.equal(recorded.business_writes_dispatched, 0); assert.equal(f.effects.reloads, 0);
  assert.equal(recorded.entries[0].protected_secret_ref, `beichengovernance.gcred${"d".repeat(32)}.1`);
  assert.equal(JSON.stringify(f.context.report).includes("PRIVATE-NOT-EXPORTED"), false);
  assert.equal(f.context.ownerHold, true);
  assert.equal((await runStage(f.context, { stage: "public-keys" })).outcome, "failed");
  assert.equal(f.effects.pages, 1);
});

test("public key capture rejects changed owner, invalid references and nonadvancing pagination", async () => {
  for (const changed of ["owner", "reference", "page"]) {
    const f = ownerDocumentFixture();
    if (changed === "owner") { const call = f.context.call; f.context.call = async (...args) => ({ ...await call(...args), person_id: "other" }); }
    else f.context.peer.page.evaluate = async () => ({ result: { records: changed === "reference"
      ? [{ credential_record_id: "not-a-governance-id", credential_revision: 1 }] : [], total: 1, offset: 0 } });
    assert.equal((await runStage(f.context, { stage: "public-keys" })).outcome, "failed");
    assert.equal(f.context.report.public_credential_refs.complete, false); assert.equal(f.effects.reloads, 0);
  }
});
