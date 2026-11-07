import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const probe = fileURLToPath(new URL("./isolated-console-probe-20261104.mjs", import.meta.url));
const wrapper = fileURLToPath(new URL("./isolated-live-console-20261104.ps1", import.meta.url));
const workspace = fileURLToPath(new URL("../../", import.meta.url));
const digest = (text) => createHash("sha256").update(text).digest("hex");
const jsonEvents = (text) => text.split(/\r?\n/).flatMap((line) => {
  try { return [JSON.parse(line)]; } catch { return []; }
});

function execute(command, args, chunks = []) {
  return new Promise((done) => {
    const child = execFile(command, args, { cwd: workspace, windowsHide: true, timeout: 20_000, maxBuffer: 256 * 1024 },
      (error, stdout, stderr) => done({ code: error ? error.code : 0, stdout, stderr }));
    for (const chunk of chunks) child.stdin.write(chunk);
    child.stdin.end();
  });
}

test("credential-free probe accepts split lines and sequential stages, returning only digests", async () => {
  const first = "NO_CREDENTIAL_SENTINEL_ONE_20261104", second = "NO_CREDENTIAL_SENTINEL_TWO_20261104";
  const line = JSON.stringify({ stage: "probe", sequence: 1, text: first }) + "\n";
  const result = await execute(process.execPath, [probe], [line.slice(0, 30), line.slice(30),
    JSON.stringify({ stage: "probe", sequence: 2, text: second }) + "\n", '{"stage":"exit"}\n']);
  assert.equal(result.code, 0);
  const events = jsonEvents(result.stdout);
  assert.deepEqual(events.filter((row) => row.event === "console_probe_receipt").map((row) => [row.sequence, row.text_sha256]),
    [[1, digest(first)], [2, digest(second)]]);
  assert.equal(events[0].stdin_is_tty, false);
  assert.equal(events.at(-1).event, "console_probe_normal_exit");
  assert.equal(events.at(-1).receipts, 2);
  assert.equal(result.stdout.includes(first) || result.stdout.includes(second), false);
});

test("missing Windows console rejects before starting even the harmless probe", { skip: process.platform !== "win32" }, async () => {
  const result = await execute("pwsh.exe", ["-NoProfile", "-File", wrapper, "-Mode", "Probe"]);
  assert.notEqual(result.code, 0);
  const events = jsonEvents(result.stdout + result.stderr);
  assert.ok(events.some((row) => row.code === "isolated_console.console_input_required" && row.child_started === false));
  assert.equal(events.some((row) => row.event === "console_input_ready" || row.event === "console_probe_ready"), false);
});

test("driver mode also fails before child startup without a verified console", { skip: process.platform !== "win32" }, async () => {
  const result = await execute("pwsh.exe", ["-NoProfile", "-File", wrapper, "-Mode", "Driver",
    "-Executable", "I:/yichen/.validation/not-an-app/yichen.exe", "-RunRoot", "I:/yichen/.validation/beichen-live-20261104-unused",
    "-Python", "C:/ProgramData/anaconda3/python.exe"]);
  assert.notEqual(result.code, 0);
  const events = jsonEvents(result.stdout + result.stderr);
  assert.ok(events.some((row) => row.code === "isolated_console.console_input_required" && row.child_started === false));
  assert.equal(events.some((row) => row.event === "console_input_ready" || row.kind === "isolated_live_acceptance_20261104"), false);
});
