import assert from "node:assert/strict";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { BACKGROUND_ARGUMENTS, requireHiddenMainWindow } from "./native-background-window-20261104.mjs";
import { checkBackgroundMainWindow } from "./isolated-live-acceptance-20261104.mjs";
import { runFreshCpu } from "../release/finish-internal-release-stages.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
function pageWith(invoke) {
  return { evaluate: (callback) => vm.runInNewContext(`(${callback.toString()})()`, { window: { __TAURI_INTERNALS__: { invoke } } }) };
}

test("background launch and visibility signature match the installed Tauri API and existing main capability", async () => {
  assert.deepEqual(BACKGROUND_ARGUMENTS, ["--background"]);
  const api = await readFile(join(workspace, "node_modules/@tauri-apps/api/window.js"), "utf8");
  assert.match(api, /async isVisible\(\)\s*\{\s*return invoke\('plugin:window\|is_visible',\s*\{\s*label: this\.label\s*\}\)/);
  const capability = JSON.parse(await readFile(join(workspace, "apps/yichen-desktop/src-tauri/capabilities/default.json"), "utf8"));
  const manifest = JSON.parse(await readFile(join(workspace, "apps/yichen-desktop/src-tauri/gen/schemas/acl-manifests.json"), "utf8"));
  assert.ok(capability.windows.includes("main") && capability.permissions.includes("core:default"));
  assert.ok(manifest.core.default_permission.permissions.includes("core:window:default"));
  assert.ok(manifest["core:window"].default_permission.permissions.includes("allow-is-visible"));
  const driver = await readFile(new URL("./isolated-live-acceptance-20261104.mjs", import.meta.url), "utf8");
  assert.match(driver, /spawn\(options\.executable, \[\.\.\.BACKGROUND_ARGUMENTS\]/);
});

test("each startup phase reads only the bound main visibility once and records a strict false", async () => {
  const calls = [], report = {};
  const peer = { page: pageWith(async (name, payload) => { calls.push([name, JSON.parse(JSON.stringify(payload))]); return false; }) };
  let exits = 0;
  for (const phase of ["cdp_ready", "identity_confirmed"])
    await requireHiddenMainWindow(peer, report, phase, { onVisible: async () => { exits++; } });
  assert.deepEqual(calls, Array(2).fill(["plugin:window|is_visible", { label: "main" }]));
  assert.equal(exits, 0); assert.equal(report.background_window_observations.length, 2);
  assert.ok(report.background_window_observations.every((row) => row.visible === false && row.outcome === "observed" && row.readonly));
});

test("invalid, rejected and transport-unknown visibility never become hidden or dispatch an exit", async () => {
  for (const [page, expected] of [
    [pageWith(async () => "false"), "visibility_reply_invalid"],
    [pageWith(async () => { throw "core.window_permission_denied"; }), "visibility_rejected"],
    [{ evaluate: async () => { throw new Error("untrusted private transport detail"); } }, "visibility_transport_unknown"],
  ]) {
    const report = {}; let exits = 0;
    await assert.rejects(requireHiddenMainWindow({ page }, report, "cdp_ready", { onVisible: async () => { exits++; } }), new RegExp(expected));
    assert.equal(exits, 0); assert.equal(report.background_window_observations[0].visible, undefined);
    assert.equal(JSON.stringify(report).includes("untrusted private"), false);
  }
});

test("timed-out visibility is not replayed; a late boolean is metadata only", async () => {
  const report = {}; let resolveQuery, queries = 0, exits = 0;
  const peer = { page: { evaluate: () => { queries++; return new Promise((done) => { resolveQuery = done; }); } } };
  await assert.rejects(requireHiddenMainWindow(peer, report, "cdp_ready", { timeoutMs: 5, onVisible: async () => { exits++; } }), /visibility_timeout_unknown/);
  resolveQuery({ kind: "observed", visible: true }); await new Promise((done) => setImmediate(done));
  assert.equal(queries, 1); assert.equal(exits, 0);
  assert.deepEqual(report.background_window_observations[0].late_result, { kind: "observed", visible: true });
  assert.equal(report.background_window_observations[0].visible, undefined);
});

test("visible main attempts only the supplied owned normal exit and preserves an unknown exit without replay", async () => {
  const report = {}; let exits = 0;
  await assert.rejects(requireHiddenMainWindow({ page: pageWith(async () => true) }, report, "identity_confirmed", {
    onVisible: async () => { exits++; throw new Error("private native exit detail"); },
  }), /main_window_visible/);
  assert.equal(exits, 1); assert.equal(report.background_window_observations[0].visible, true);
  assert.deepEqual(report.background_window_observations[0].normal_owned_exit,
    { attempted: true, outcome: "unknown", code: "native_background.normal_owned_exit_failed_or_unknown" });
  assert.equal(JSON.stringify(report).includes("private native"), false);
});

test("live driver holds all new writes and uses its existing normal exit on an observed visible main", async () => {
  const peer = { page: pageWith(async () => true), exitRequested: false }, owned = { row: { pid: 4242 } };
  const context = { peer, owned, paths: { root: "inert-unit-root" }, report: {}, persist: async () => {} }; let exits = 0, completions = 0;
  await assert.rejects(checkBackgroundMainWindow(context, "cdp_ready", { nativeApi: {
    normalExit: async (observedPeer, root, label) => { assert.equal(observedPeer, peer); assert.equal(root, context.paths.root); assert.equal(label, "normal-exit"); exits++; },
    waitForOwnedCompletion: async (observedOwned) => { assert.equal(observedOwned, owned); completions++; return { complete: true }; },
  } }), /main_window_visible/);
  assert.equal(exits, 1); assert.equal(completions, 1); assert.equal(context.ownerHold, true); assert.equal(context.closed, true);
  assert.equal(context.report.status, "naturally_exited_with_hold");
});

test("live driver unconfirmed visibility holds rather than touching any window or replaying a write", async () => {
  const context = { peer: { page: pageWith(async () => null) }, report: {}, persist: async () => {} }; let exits = 0;
  await assert.rejects(checkBackgroundMainWindow(context, "identity_confirmed", { nativeApi: { normalExit: async () => { exits++; } } }), /visibility_reply_invalid/);
  assert.equal(context.ownerHold, true); assert.equal(context.closed, undefined); assert.equal(exits, 0);
});

async function cpuHarness(t, visibility) {
  const root = await mkdtemp(join(workspace, ".validation/background-cpu-unit-"));
  t.after(async () => { assert.ok(resolve(root).startsWith(resolve(workspace, ".validation") + sep)); await rm(root, { recursive: true }); });
  const installation = join(root, "installed-baseline"), evidence = join(root, "evidence"); await mkdir(evidence);
  await mkdir(join(root, ".validation"));
  const target = Object.fromEntries(["build_id", "manifest_sha256", "installer_sha256", "worker_sha256"].map((key, index) => [key, String(index + 1).repeat(64)]));
  const fresh = { target, installation, data: join(installation, "data"), fresh: { build_id: target.build_id },
    reference: { path: join(root, "inert-fresh-receipt-not-an-acceptance.json"), sha256: "5".repeat(64) } };
  const report = { processes: [], counters: { app_starts: 0, identity_creates: 0, normal_exit_dispatches: 0 } };
  const context = { report, root: evidence, workspace: root, target, persist: async () => {} };
  const person = "a".repeat(64), device = "b".repeat(32), ws = "c".repeat(32);
  const process = { pid: 42, executable: join(installation, "yichen.exe"), creation_ticks_utc: "1234567890" };
  let reads = 0, cpu = 0, exits = 0, registered = false;
  const peer = { page: pageWith(async (name, payload) => {
    assert.equal(name, "plugin:window|is_visible"); assert.equal(payload.label, "main"); return visibility[reads++];
  }) };
  const nativeApi = { availablePort: async () => 32123, nativeEnvironment: () => ({}),
    startOwned: (exe, args) => { assert.equal(exe, process.executable); assert.deepEqual(args, ["--background"]); return { row: process }; },
    connectNative: async (_port, _report, _owned, url) => { assert.equal(url, "http://tauri.localhost/"); return peer; },
    invoke: async (_peer, name) => {
      if (name === "identity_auth_status") return registered ? { phase: "authenticated", session_kind: "formal_device", person_id: person, device_id: device, personal_workspace_id: ws } : { phase: "locked", identity_count: 0 };
      if (name === "identity_create") {
        const path = join(fresh.data, "identities", person, "formal.yid"); await mkdir(dirname(path), { recursive: true }); await writeFile(path, "inert synthetic identity fixture"); registered = true;
        return { status: { phase: "backup_confirmation_required", person_id: person, device_id: device }, device_created: true, package_location: path };
      }
      if (name === "identity_confirm_backup") return { status: { person_id: person, device_id: device } };
      assert.equal(name, "desktop_version_maintenance");
      return { release: { build_id: target.build_id }, program_root: installation, installation_root: installation, data_root: fresh.data, pending: null };
    }, findOwnedProcess: async () => process,
    normalExit: async (observedPeer, _root, _label, observedProcess, before) => {
      assert.equal(observedPeer, peer); assert.equal(observedProcess, process); exits++; await before();
      report.natural_exit = { code: 0, signal: null }; report.exit_acknowledgement = { kind: "acknowledged", accepted: true };
    }, waitForOwnedCompletion: async () => ({ complete: true, timed_out: false, missing_facts: [] }) };
  return { context, fresh, nativeApi, ownerApi: { runFreshInstalledCpuSpeech: async () => { cpu++; report.installed_cpu_speech = { status: "passed" }; } },
    counts: () => ({ reads, cpu, exits }) };
}

test("fresh CPU visible-at-ready exits only its child before registering and retains a failed phase", async (t) => {
  const f = await cpuHarness(t, [true]);
  await assert.rejects(runFreshCpu(f.context, null, f.fresh, null, f), /main_window_visible/);
  assert.deepEqual(f.counts(), { reads: 1, cpu: 0, exits: 1 }); assert.equal(f.context.report.counters.identity_creates, 0);
  assert.equal(f.context.report.application_output_completion.complete, true);
});

test("fresh CPU visible-after-confirmation exits normally without synthesizing and cannot reclaim its first-start claim", async (t) => {
  const f = await cpuHarness(t, [false, true]);
  await assert.rejects(runFreshCpu(f.context, null, f.fresh, null, f), /main_window_visible/);
  assert.deepEqual(f.counts(), { reads: 2, cpu: 0, exits: 1 }); assert.equal(f.context.report.counters.identity_creates, 1);
  await assert.rejects(runFreshCpu(f.context, null, f.fresh, null, f), /EEXIST/);
  assert.deepEqual(f.counts(), { reads: 2, cpu: 0, exits: 1 });
});

test("fresh CPU still requires exact acknowledgement and complete output after a visible-window exit", async (t) => {
  for (const failure of ["acknowledgement", "output"]) {
    const f = await cpuHarness(t, [true]);
    if (failure === "output") f.nativeApi.waitForOwnedCompletion = async () => ({ complete: false, timed_out: true, missing_facts: ["stdout_eof"] });
    else {
      const normalExit = f.nativeApi.normalExit;
      f.nativeApi.normalExit = async (...args) => { await normalExit(...args); f.context.report.exit_acknowledgement.accepted = false; };
    }
    await assert.rejects(runFreshCpu(f.context, null, f.fresh, null, f), /main_window_visible/);
    assert.equal(f.context.report.background_window_observations[0].normal_owned_exit.code,
      failure === "output" ? "split_acceptance.fresh_application_output_incomplete" : "split_acceptance.fresh_normal_exit_unproved");
    assert.equal(f.counts().exits, 1); assert.equal(f.counts().cpu, 0);
  }
});
