import test from "node:test";
import assert from "node:assert/strict";
import { resolve } from "node:path";
import { observeStartup, parseArguments, prepareFixture } from "./runtime-channel-startup.mjs";

const path = (name) => resolve("unit-fixtures", name);
const args = () => ["--installation", path("installation"), "--executable", path("build/desktop.exe"),
  "--evidence", path("new-evidence"), "--beichen-runtime", path("beichen"), "--postgres-runtime", path("postgres"),
  "--workbench-runtime", path("workbench"), "--playwright-package", path("playwright/index.mjs")];

test("arguments are explicit, absolute, non-overlapping and reject duplicate or unrelated commands", () => {
  assert.equal(parseArguments(args()).executable, path("build/desktop.exe"));
  assert.throws(() => parseArguments([]));
  assert.throws(() => parseArguments([...args().slice(2), "--installation", "relative"]));
  const duplicate = args(); duplicate[2] = "--installation";
  assert.throws(() => parseArguments(duplicate));
  const overlap = args(); overlap[5] = path("installation/new-evidence");
  assert.throws(() => parseArguments(overlap));
  const existing = args(); existing[3] = path("installation/yichen.exe");
  assert.throws(() => parseArguments(existing));
  assert.throws(() => parseArguments([...args(), "--initialize", "identity"]));
});

function harness({ failure = null, complete = true, exitCode = 0 } = {}) {
  const calls = [];
  const peer = { executable: path("installation/unique.exe"), installation: path("installation"), directory: path("evidence"),
    dataRoot: path("evidence/data"), profile: path("evidence/profile"), temp: path("evidence/temp") };
  const report = { status: "running", commands: [] };
  const completion = { complete, child_exit: { code: exitCode, signal: null } };
  const owned = { row: { pid: 42 } };
  const ports = {
    availablePort: async () => 12345,
    startOwned: (exe, argv, options) => {
      calls.push("launch"); assert.equal(exe, peer.executable); assert.deepEqual(argv, []);
      assert.equal(options.env.TEMP, peer.temp);
      assert.equal(options.env.YICHEN_DATA_ROOT, peer.dataRoot);
      assert.equal(options.env.YICHEN_BEICHEN_RUNTIME_ROOT, path("beichen"));
      return owned;
    },
    connectNative: async (port, record, child, url) => {
      calls.push("connect"); assert.equal(url, "http://tauri.localhost/"); assert.equal(child, owned);
      if (failure === "connect") throw new Error("original connect failure");
      return { record };
    },
    invoke: async (_session, name, command, payload) => {
      calls.push(command); assert.equal(name, "desktop_bootstrap_health"); assert.deepEqual(payload, {});
      if (failure === "health") throw new Error("original health outcome unknown");
      return { status: "ready", webview2_version: "selected-test-version" };
    },
    normalExit: async () => { calls.push("exit"); if (failure === "exit") throw new Error("original exit outcome unknown"); },
    waitForOwnedCompletion: async (_owned, options) => { calls.push("completion"); assert.equal(options.timeoutMs, 30_000); return completion; },
    persist: async (stage) => {
      if (failure === "persist" && stage === "bootstrap_health_observed") throw new Error("original persistence failure");
    },
  };
  const plan = { runtime_roots: Object.fromEntries(["beichen", "postgres", "workbench"].map((key) => [key, { path: path(key) }])) };
  return { calls, report, run: () => observeStartup(peer, plan, report, ports) };
}

test("startup uses one original packaged page, health, normal exit and complete output", async () => {
  const fixture = harness(); const report = await fixture.run();
  assert.equal(report.status, "passed");
  assert.deepEqual(fixture.calls, ["launch", "connect", "desktop.bootstrap_health", "exit", "completion"]);
  assert.equal(report.webview_version_evidence.selected, "selected-test-version");
  assert.equal(report.webview_version_evidence.controller_observed, null);
});

for (const failure of ["connect", "health", "persist", "exit"]) {
  test(`${failure} failure retains original evidence and observes output without retry`, async () => {
    const fixture = harness({ failure }); const report = await fixture.run();
    assert.equal(report.status, "HOLD"); assert.equal(report.failure.replay, false);
    assert.equal(report.failure.stage, failure === "connect" ? "native_connect" : failure === "exit" ? "normal_exit" : "bootstrap_health");
    assert.equal(fixture.calls.at(-1), "completion");
    assert.equal(fixture.calls.filter((value) => value === "desktop.bootstrap_health").length, failure === "connect" ? 0 : 1);
    assert.equal(fixture.calls.filter((value) => value === "exit").length, failure === "connect" ? 0 : 1);
    assert.equal(report.output_completion.complete, true);
  });
}

test("failed executable copy retains input and failure evidence without cleanup or App launch", async () => {
  const options = parseArguments(args());
  const written = new Map();
  let copies = 0;
  const filesystem = {
    ordinary: async () => {}, absent: async () => true, mkdir: async () => {},
    writeFile: async (destination, content, settings) => {
      assert.equal(settings.flag, "wx"); written.set(destination, JSON.parse(content));
    },
    copyFile: async (source, destination, flags) => {
      copies += 1; assert.equal(source, options.executable);
      assert.match(destination, /yichen-runtime-channel-startup-[a-f0-9-]+\.exe$/);
      assert.notEqual(flags, 0);
      throw new Error("original copy failure");
    },
  };
  await assert.rejects(prepareFixture(options, filesystem), /original copy failure/);
  assert.equal(copies, 1);
  assert.ok(written.has(resolve(options.evidence, "inputs.json")));
  const report = written.get(resolve(options.evidence, "report.json"));
  assert.equal(report.status, "HOLD"); assert.equal(report.app_started, false);
  assert.equal(report.failure, "original copy failure");
  assert.deepEqual(report.commands, []); assert.equal(report.output_completion, null);
  assert.equal(report.automatic_cleanup, false); assert.equal(report.original_inputs_preserved, true);
});

for (const scenario of [{ complete: false }, { exitCode: 101 }]) {
  test(`normal exit never passes incomplete or failed owned output ${JSON.stringify(scenario)}`, async () => {
    const fixture = harness(scenario);
    assert.equal((await fixture.run()).status, "HOLD");
    assert.equal(fixture.calls.filter((value) => value === "exit").length, 1);
  });
}
