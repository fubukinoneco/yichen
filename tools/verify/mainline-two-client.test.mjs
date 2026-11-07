import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { lstat, mkdir, mkdtemp, readFile, readdir, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, resolve, sep } from "node:path";
import test from "node:test";
import { invoke, selectNativePage } from "./native-session.mjs";
import { admitResourceCopy, attachCommandJournal, childEnvironment, createFreshFixture, hasUnknown, parseArguments, RESOURCE_COPY_LIMITS,
  saveCommunicationFile, selectFixtureFiles, settleOwnedPeers, validatePlan, waitForCuaReceipt } from "./mainline-two-client.mjs";

const digest = (value) => createHash("sha256").update(value).digest("hex");
async function fixture(t) {
  const workspace = await mkdtemp(resolve(tmpdir(), "yichen-two-client-unit-"));
  t.after(async () => {
    const actual = await realpath(workspace);
    assert.equal(dirname(actual).toLowerCase(), (await realpath(tmpdir())).toLowerCase());
    assert.ok(basename(actual).startsWith("yichen-two-client-unit-") && !(await lstat(workspace)).isSymbolicLink());
    await rm(actual, { recursive: true, force: true });
  });
  await mkdir(resolve(workspace, ".validation"));
  await mkdir(resolve(workspace, "tests/fixtures"), { recursive: true });
  const file = async (name, content = `inert synthetic ${name}`) => {
    const path = resolve(workspace, name);
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, content, { flag: "wx" });
    return { path, sha256: digest(content) };
  };
  const executable = await file("source/yichen-desktop.exe");
  const playwright = await file("source/playwright/index.js");
  const runtime_roots = {};
  for (const [key, entry] of Object.entries({ beichen: "beichen-sidecar.exe", postgres: "bin/postgres.exe", workbench: "llm-workbench-sidecar.exe" })) {
    const source = await file(`runtime/${key}/${entry}`);
    runtime_roots[key] = { path: resolve(workspace, "runtime", key), sha256: source.sha256 };
  }
  const fixtures = {};
  for (const key of ["image", "animation", "sticker", "file"]) fixtures[key] = await file(`tests/fixtures/${key}.bin`);
  return { workspace, options: { workspace, fixtureRoot: resolve(workspace, ".validation/run") },
    plan: { schema_version: 1, executable, playwright_package: playwright.path, runtime_roots, resources: [], fixtures } };
}

test("execution is explicit, fresh-only and limited to a project validation child", () => {
  const workspace = resolve("synthetic-workspace");
  const args = ["--execute-two-client", "--plan", "plan.json", "--workspace", workspace];
  assert.ok(parseArguments(args).fixtureRoot.startsWith(resolve(workspace, ".validation") + sep));
  assert.throws(() => parseArguments(args.slice(1)), /explicit_execution/);
  assert.throws(() => parseArguments([...args, "--resume", "old"]), /unknown_argument/);
  assert.throws(() => parseArguments([...args, "--plan", "again"]), /duplicate_argument/);
  assert.throws(() => parseArguments([...args, "--fixture-root", "data"]), /outside_validation/);
});

test("the plan has exact executable/runtime sources and no implicit auth/model or arbitrary staging fields", async (t) => {
  const f = await fixture(t);
  assert.equal(validatePlan(f.plan), f.plan);
  for (const mutation of ["model", "missing_runtime", "bad_hash", "data_resource", "unknown_root"]) {
    const plan = structuredClone(f.plan);
    if (mutation === "model") plan.real_model_config = "private";
    else if (mutation === "missing_runtime") delete plan.runtime_roots.workbench;
    else if (mutation === "bad_hash") plan.executable.sha256 = "unknown";
    else if (mutation === "data_resource") plan.resources.push({ source: f.workspace, destination: "data" });
    else plan.runtime_roots.unknown = plan.runtime_roots.beichen;
    assert.throws(() => validatePlan(plan), /mainline_two_client/);
  }
});

test("two ordinary executable copies and empty independent Data are created without adopting any existing root", async (t) => {
  const f = await fixture(t);
  const paths = await createFreshFixture(f.options, f.plan);
  assert.equal(paths.peers.length, 2);
  assert.deepEqual(paths.peers.map((peer) => peer.address), ["127.0.0.2", "127.0.0.3"]);
  assert.notEqual(paths.peers[0].executable, paths.peers[1].executable);
  for (const peer of paths.peers) {
    assert.deepEqual(await readdir(peer.dataRoot), []);
    assert.equal(digest(await readFile(peer.executable)), f.plan.executable.sha256);
  }
  await assert.rejects(createFreshFixture(f.options, f.plan), { code: "EEXIST" });
  assert.equal(digest(await readFile(f.plan.executable.path)), f.plan.executable.sha256);
});

test("redirected fixture parents and stale executable seals fail before creating Data", async (t) => {
  const f = await fixture(t);
  await mkdir(resolve(f.workspace, "outside"));
  await symlink(resolve(f.workspace, "outside"), resolve(f.workspace, ".validation/redirected"), "junction");
  await assert.rejects(createFreshFixture({ ...f.options, fixtureRoot: resolve(f.workspace, ".validation/redirected/run") }, f.plan), /ordinary_source|redirected/);
  assert.deepEqual(await readdir(resolve(f.workspace, "outside")), []);
  await writeFile(f.plan.executable.path, "changed input");
  await assert.rejects(createFreshFixture(f.options, f.plan), /source_seal_mismatch/);
});

test("the child receives only OS basics and explicit isolated runtime/Data/profile/temp inputs", async (t) => {
  const f = await fixture(t);
  const paths = await createFreshFixture(f.options, f.plan);
  const peer = paths.peers[0];
  const env = childEnvironment(f.plan, peer, 29000, { SystemRoot: "C:\\Windows", PATH: "explicit-os-path",
    YICHEN_AUTH_BYPASS: "1", YICHEN_DEV_FAKE: "1", YICHEN_DATA_ROOT: "private-data", OPENAI_API_KEY: "real-account-secret",
    YICHEN_TEST_VOLC_CHANNEL_CONFIG: "private-channels", WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--disable-web-security" });
  assert.equal(env.YICHEN_DATA_ROOT, peer.dataRoot);
  assert.equal(env.WEBVIEW2_USER_DATA_FOLDER, peer.profile);
  assert.equal(env.TEMP, peer.temp);
  assert.equal(env.TMP, peer.temp);
  assert.equal(env.YICHEN_LLM_WORKBENCH_RUNTIME_ROOT, f.plan.runtime_roots.workbench.path);
  assert.ok(!JSON.stringify(env).includes("private") && !JSON.stringify(env).includes("secret") && !JSON.stringify(env).includes("disable-web-security"));
  assert.equal(env.YICHEN_AUTH_BYPASS, undefined);
});

test("native command id/trace is durably admitted before the one original IPC, including late Unknown observation", async () => {
  const journal = [];
  let submitted = 0, complete;
  const peer = { label: "host", record: {}, page: { evaluate: (_fn, { request }) => {
    submitted++;
    assert.equal(journal[0].kind, "native_submission");
    assert.equal(journal[0].command_id, request.command_id);
    return new Promise((done) => { complete = () => done({ response: { command_id: request.command_id,
      outcome: { status: "succeeded", data: { observed: true } } } }); });
  } } };
  attachCommandJournal(peer, (row) => journal.push(structuredClone(row)));
  let late = 0;
  peer.persistObservation = async () => { late++; };
  await assert.rejects(invoke(peer, "synthetic", "synthetic.command", {}, { timeoutMs: 5 }), /native_outcome_unknown/);
  assert.equal(submitted, 1);
  const original = peer.record.commands[0].command_id;
  assert.ok(hasUnknown({ peers: [peer.record], dialogs: [] }));
  complete();
  await new Promise((done) => setImmediate(done));
  assert.equal(submitted, 1);
  assert.equal(peer.record.commands[0].command_id, original);
  assert.equal(peer.record.commands[0].late_result.command_binding_valid, true);
  assert.equal(late, 1);
});

test("failed pre-submission evidence admission never dispatches the native mutation", async () => {
  let calls = 0;
  const peer = { label: "host", record: {}, page: { evaluate: () => { calls++; } } };
  attachCommandJournal(peer, () => { throw new Error("evidence unavailable"); });
  await assert.rejects(invoke(peer, "synthetic", "synthetic.command", {}), /evidence unavailable/);
  assert.equal(calls, 0);
});

test("native selection plus the matching CUA receipt is required before registration, not a fabricated item-ref", async (t) => {
  const f = await fixture(t);
  const paths = await createFreshFixture(f.options, f.plan);
  const peer = { ...paths.peers[0], owned: { row: { pid: 42 } } };
  const events = [];
  let selection = [peer.fixtureFiles.animation, peer.fixtureFiles.image];
  peer.page = { evaluate: async () => { events.push("real_plugin_open"); return selection; } };
  const context = { plan: f.plan, persist: async () => {},
    dialogTicket: async () => ({ nonce: "a".repeat(32), outcome: "pending" }),
    cuaReceipt: async () => { events.push("cua_receipt"); return { status: "completed", selected_paths: selection }; },
    call: async (_peer, name, _command, payload) => {
      events.push("register"); assert.equal(name, "system_file_picker_register");
      assert.deepEqual(payload.selected_paths, selection);
      return { request_id: payload.request.request_id, selection_id: "native-selection", status: "selected",
        items: selection.map((_path, index) => ({ kind: "file", item_ref: `native-ref-${index}` })) };
    } };
  assert.deepEqual(await selectFixtureFiles(context, peer, ["image", "animation"]), ["native-ref-0", "native-ref-1"]);
  assert.deepEqual(events, ["real_plugin_open", "cua_receipt", "register"]);
  events.length = 0;
  selection = [peer.fixtureFiles.image, f.plan.fixtures.animation.path];
  await assert.rejects(selectFixtureFiles(context, peer, ["image", "animation"]), /cua_native_selection_mismatch/);
  assert.ok(!events.includes("register"));
  events.length = 0;
  selection = [peer.fixtureFiles.image, peer.fixtureFiles.animation];
  context.cuaReceipt = async () => { throw new Error("missing real CUA operation"); };
  await assert.rejects(selectFixtureFiles(context, peer, ["image", "animation"]), /missing real CUA/);
  assert.ok(!events.includes("register"));
});

test("CUA receipt cannot adopt an old nonce and an absent receipt times out without creating one", async (t) => {
  const f = await fixture(t);
  const ticket = { nonce: "a".repeat(32), peer: "host", operation: "native_open" };
  const path = resolve(f.workspace, "receipt.json");
  let clock = 0;
  await assert.rejects(waitForCuaReceipt(path, ticket, { timeoutMs: 2, now: () => clock, pause: async () => { clock++; } }), /unknown_no_replay/);
  await writeFile(path, JSON.stringify({ schema_version: 1, ...ticket, nonce: "b".repeat(32), status: "completed", selected_paths: [] }));
  await assert.rejects(waitForCuaReceipt(path, ticket), /cua_receipt_invalid/);
});

test("explicit Save As needs its own receipt and real new bytes; missing receipt never triggers another save or cleanup", async (t) => {
  const f = await fixture(t);
  const paths = await createFreshFixture(f.options, f.plan);
  const peer = { ...paths.peers[0], owned: { row: { pid: 42 } } };
  const bytes = Buffer.from("synthetic received material");
  const file = { display_name: "material.bin", file_ref: { file_id: "a".repeat(32), byte_length: bytes.length, sha256: digest(bytes) } };
  const target = resolve(peer.downloads, `${file.file_ref.file_id}-${file.display_name}`);
  let calls = 0;
  const context = { persist: async () => {}, dialogTicket: async () => ({ nonce: "b".repeat(32), outcome: "pending" }),
    cuaReceipt: async () => { throw new Error("no real save receipt"); },
    call: async (_peer, name, _command, payload, options) => {
      calls++; assert.equal(name, "beichen_conversation_file_download");
      assert.deepEqual(payload.reference, { kind: "file", file_ref: file.file_ref });
      assert.ok(options.activeDialog);
      await writeFile(target, bytes, { flag: "wx" });
      return { version: 1, status: "saved", file_name: basename(target), byte_length: bytes.length };
    } };
  const request = { endpoint: { peer, downloads: peer.downloads }, workspaceId: "workspace", conversationId: "thread", messageId: "message", file };
  await assert.rejects(saveCommunicationFile(context, request), /no real save receipt/);
  assert.equal(calls, 1);
  assert.deepEqual(await readFile(target), bytes);
  await assert.rejects(saveCommunicationFile(context, request), /target_must_be_new/);
  assert.equal(calls, 1);
});

test("a lost exit transport acknowledgement is not completion unless the exact original process and all output ended", () => {
  const peer = { commands: [{ command: "desktop.exit_confirm", command_id: "original-exit", outcome: "unknown" }] };
  const report = { peers: [peer], dialogs: [] };
  assert.equal(hasUnknown(report), true);
  peer.natural_exit = { code: 0, signal: null };
  assert.equal(hasUnknown(report), true);
  peer.output_completion = { complete: true };
  assert.equal(hasUnknown(report), false);
  peer.commands[0].command = "conversation.message_send";
  assert.equal(hasUnknown(report), true, "natural exit never launders an unknown business mutation");
});

function lifecycle() {
  const report = { status: "running", peers: [{ commands: [] }, { commands: [] }], dialogs: [], cases: { status: "passed" } };
  const peers = report.peers.map((record, index) => ({ record, session: { label: String(index) }, owned: {},
    directory: `peer-${index}`, installation: `installation-${index}`, dataRoot: `data-${index}`, profile: `webview-${index}` }));
  const exits = [];
  const ports = { persist: async () => {}, normalExit: async (session) => { exits.push(session.label); },
    waitForOwnedCompletion: async () => ({ complete: true, child_exit: { code: 0, signal: null } }),
    observeScopedCold: async () => ({ inventory_complete: true, scope_classification_complete: true, processes: [],
      unresolved_relevant_processes: [], writer_lock: { exclusive_read_open: true }, postmaster_pid_exists: false }) };
  return { report, peers, ports, exits };
}

test("success requires both natural exits, complete owned output and scoped cold evidence", async () => {
  const f = lifecycle();
  await settleOwnedPeers(f.report, f.peers, f.ports);
  assert.equal(f.report.status, "passed");
  assert.deepEqual(f.exits, ["1", "0"]);
  await assert.rejects(async () => {
    f.report.status = "running";
    await settleOwnedPeers(f.report, f.peers, { ...f.ports, persist: async () => { throw new Error("no second lifecycle"); } });
  }, /no second lifecycle/);
  assert.deepEqual(f.exits, ["1", "0"], "normal exit was not replayed");
});

test("Unknown submission or CUA waitpoint retains both Apps without dispatching even an exit", async () => {
  for (const kind of ["native", "dialog", "prior_hold"]) {
    const f = lifecycle();
    if (kind === "native") f.report.peers[0].commands.push({ command_id: "original", outcome: "unknown" });
    else if (kind === "dialog") f.report.dialogs.push({ nonce: "original", outcome: "pending" });
    else f.report.status = "HOLD";
    await settleOwnedPeers(f.report, f.peers, f.ports);
    assert.equal(f.report.status, "HOLD");
    assert.deepEqual(f.exits, []);
  }
});

test("missing output completion or failed exit becomes HOLD, not success or a second exit", async () => {
  for (const failure of ["output", "exit", "cold"]) {
    const f = lifecycle();
    if (failure === "output") f.ports.waitForOwnedCompletion = async () => ({ complete: false });
    else if (failure === "exit") f.ports.normalExit = async (session) => { f.exits.push(session.label); throw new Error("Unknown exit"); };
    else f.ports.observeScopedCold = async () => ({ inventory_complete: false });
    await settleOwnedPeers(f.report, f.peers, f.ports);
    assert.equal(f.report.status, "HOLD");
    assert.deepEqual(f.exits, ["1"]);
  }
});

test("the lifecycle uses the original communication cases and contains no legacy termination or paid-model path", async () => {
  const source = await readFile(new URL("./mainline-two-client.mjs", import.meta.url), "utf8");
  assert.match(source, /runServerCommunicationCases\(/u);
  assert.ok(!/taskkill|Stop-Process|\.kill\(|configureVolcengine|YICHEN_TEST_VOLC/iu.test(source));
  assert.match(source, /native\.normalExit/u);
  assert.match(source, /native\.waitForOwnedCompletion/u);
  assert.match(source, /\.receipt\.json/u);
});

test("fixed file-worker resources copy to both original production layouts while other runtimes remain refused", async (t) => {
  const f = await fixture(t);
  const source = resolve(f.workspace, "explicit/file-worker");
  await mkdir(source, { recursive: true });
  const bytes = Buffer.from("inert file-worker copy fixture, not an executable");
  await writeFile(resolve(source, "yichen-file-worker.exe"), bytes);
  await writeFile(resolve(source, "file-worker-manifest.json"), '{"fixture_only":true}\n');
  f.plan.resources = [{ source, destination: "runtime/file-worker" }];
  const paths = await createFreshFixture(f.options, f.plan);
  for (const peer of paths.peers) {
    assert.deepEqual(await readFile(resolve(peer.installation, "runtime/file-worker/yichen-file-worker.exe")), bytes);
    assert.equal(JSON.parse(await readFile(resolve(peer.installation, "runtime/file-worker/file-worker-manifest.json"), "utf8")).fixture_only, true);
  }
  assert.equal(paths.copied_resources.length, 4);
  for (const destination of ["runtime/other", "runtime/postgresql", "runtime/file-worker-extra", "runtime/file-worker/../unknown", "runtime/file-worker/nested"]) {
    assert.throws(() => validatePlan({ ...f.plan, resources: [{ source, destination }] }), /resource_scope_invalid/);
  }
  const allowed = ["assets", "tool_packages", "runtime/ocr-runtime", "runtime/model-assets", "runtime/file-worker", "runtime/beichen-sidecar", "runtime/ocr-runtime-manifest.json", "yichen-model-assets-manifest.json"];
  const resource = (destination) => ({ source: destination === "runtime/beichen-sidecar" ? f.plan.runtime_roots.beichen.path : source, destination });
  assert.doesNotThrow(() => validatePlan({ ...f.plan, resources: allowed.map(resource) }));
  assert.throws(() => validatePlan({ ...f.plan, resources: [...allowed, "runtime/anything"].map(resource) }), /resource_scope_invalid/);
});

test("file-worker resource descendants still reject reparse points instead of following them", async (t) => {
  const f = await fixture(t);
  const source = resolve(f.workspace, "explicit/file-worker");
  const outside = resolve(f.workspace, "do-not-copy");
  await mkdir(source, { recursive: true }); await mkdir(outside);
  await writeFile(resolve(outside, "not-a-resource.bin"), "synthetic unrelated material");
  await symlink(outside, resolve(source, "redirected"), "junction");
  f.plan.resources = [{ source, destination: "runtime/file-worker" }];
  await assert.rejects(createFreshFixture(f.options, f.plan), /resource_alias_refused/);
  assert.deepEqual(await readdir(outside), ["not-a-resource.bin"]);
});

test("resource copy budgets retain their exact file and byte limits after adding one allowed directory", () => {
  assert.deepEqual(RESOURCE_COPY_LIMITS, { files: 250_000, bytes: 10 * 1024 ** 3 });
  const exact = { files: RESOURCE_COPY_LIMITS.files - 1, bytes: RESOURCE_COPY_LIMITS.bytes - 1 };
  assert.doesNotThrow(() => admitResourceCopy(exact, 1));
  assert.deepEqual(exact, RESOURCE_COPY_LIMITS);
  assert.throws(() => admitResourceCopy({ files: RESOURCE_COPY_LIMITS.files, bytes: 0 }, 1), /resource_budget_exceeded/);
  assert.throws(() => admitResourceCopy({ files: 0, bytes: RESOURCE_COPY_LIMITS.bytes }, 1), /resource_budget_exceeded/);
});

test("custom-protocol source EXE is accepted but a dev-server page never substitutes for the original App page", async (t) => {
  const f = await fixture(t);
  assert.equal(validatePlan(f.plan).executable.path, f.plan.executable.path);
  assert.equal(basename(f.plan.executable.path), "yichen-desktop.exe");
  const dev = { url: () => "http://127.0.0.1:1420/" };
  const app = { url: () => "http://tauri.localhost/" };
  assert.equal(selectNativePage([dev], "http://tauri.localhost/"), null);
  assert.equal(selectNativePage([dev, app], "http://tauri.localhost/"), app);
  const source = await readFile(new URL("./mainline-two-client.mjs", import.meta.url), "utf8");
  assert.ok(source.includes('native.connectNative(port, peer.record, peer.owned, "http://tauri.localhost/")'));
});

test("fixed sticker codec copies only the same sealed Beichen bundle and still rejects unrelated runtimes", async (t) => {
  const f = await fixture(t);
  const source = f.plan.runtime_roots.beichen.path;
  await mkdir(resolve(source, "_internal"));
  await writeFile(resolve(source, "_internal/fixture.data"), "inert complete-bundle dependency");
  f.plan.resources = [{ source, destination: "runtime/beichen-sidecar" }];
  assert.doesNotThrow(() => validatePlan(f.plan));
  const paths = await createFreshFixture(f.options, f.plan);
  for (const peer of paths.peers) {
    assert.equal(digest(await readFile(resolve(peer.installation, "runtime/beichen-sidecar/beichen-sidecar.exe"))), f.plan.runtime_roots.beichen.sha256);
    assert.equal(await readFile(resolve(peer.installation, "runtime/beichen-sidecar/_internal/fixture.data"), "utf8"), "inert complete-bundle dependency");
  }
  for (const destination of ["runtime/arbitrary", "runtime/beichen-sidecar-extra", "runtime/beichen-sidecar-manifest.json"]) {
    assert.throws(() => validatePlan({ ...f.plan, resources: [{ source, destination }] }), /resource_scope_invalid/);
  }
  assert.throws(() => validatePlan({ ...f.plan, resources: [{ source: resolve(f.workspace, "old-bundle"), destination: "runtime/beichen-sidecar" }] }), /beichen_resource_source_mismatch/);
  assert.deepEqual(RESOURCE_COPY_LIMITS, { files: 250_000, bytes: 10 * 1024 ** 3 });
});

test("a changed sealed Beichen source is refused before any isolated installation is created", async (t) => {
  const f = await fixture(t);
  const source = f.plan.runtime_roots.beichen.path;
  f.plan.resources = [{ source, destination: "runtime/beichen-sidecar" }];
  await writeFile(resolve(source, "beichen-sidecar.exe"), "changed from reviewed bundle");
  await assert.rejects(createFreshFixture(f.options, f.plan), /source_seal_mismatch/);
  assert.deepEqual(await readdir(resolve(f.workspace, ".validation")), []);
});

test("loopback advertisements do not claim that the production wildcard listener was restricted", async () => {
  const source = await readFile(new URL("./mainline-two-client.mjs", import.meta.url), "utf8");
  assert.ok(source.includes('production_listen_address: "0.0.0.0"'));
  assert.ok(source.includes("listener_reconfigured_by_runner: false, firewall_reconfigured_by_runner: false"));
  assert.ok(source.includes("not confined to loopback") && source.includes("Fresh synthetic identities, original TLS and owner approval"));
});
