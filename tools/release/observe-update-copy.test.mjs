import assert from "node:assert/strict";
import { lstat, mkdtemp, mkdir, readFile, rmdir, symlink, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { bindCopyObservationPaths, copyObservationExpectation, createCopyObservation, parseCopyProgress } from "./observe-update-copy.mjs";
import { observeCommit, startObservedUpdateInstaller } from "./verify-internal-release-update.mjs";

const temp = "C:\\Fixture\\Temp";
const source = temp + "\\nsm123A.tmp\\payload";
const backup = "D:\\Fixture\\Evidence\\backup";
const session = "a".repeat(64);
const build = "b".repeat(64);
const attempt = {
  candidateRoot: "\\\\?\\" + source, candidateBuildId: build,
  backupRoot: backup, journalPath: backup + "\\yichen-upgrade-" + session + "\\maintenance-journal.json",
  sessionId: session,
  request: { candidate_root: source, expected_build_id: build, backup_root: backup, session_id: session },
};

function progress({ stage = "staging", elapsed = 20, tail = "" } = {}) {
  const text = "\uFEFF[progress]\r\nschema_version=1\r\nstage=" + stage + "\r\nelapsed_ms=" + elapsed + "\r\n" + tail;
  return Buffer.from(text.padEnd(2048, " "), "utf16le");
}

const totals = "counts_scope=current_copy_tree\r\nfiles_total=7\r\nbytes_total=800\r\n";
const completed = "files_done=7\r\nbytes_done=800\r\n";
const expectation = copyObservationExpectation([
  { path: "README.txt", size_bytes: 42 },
  { path: "runtime/file-worker/yichen-file-worker.exe", size_bytes: 100 },
  { path: "runtime/file-worker/file-worker-manifest.json", size_bytes: 10 },
  { path: "data/do-not-observe.bin", size_bytes: 100 },
  { path: "other/unknown.bin", size_bytes: 100 },
  { path: "other/unused.bin", size_bytes: 100 },
  { path: "other/remaining.bin", size_bytes: 100 },
]);

test("copy observation accepts only the selected NSIS payload and exact attempt stage", () => {
  const bound = bindCopyObservationPaths(attempt);
  assert.equal(bound.source, source);
  assert.equal(bound.progress, temp + "\\nsm123A.tmp\\update-progress-1.ini");
  assert.equal(bound.stage, backup + "\\yichen-upgrade-" + session + "\\new-program");
  const selectedByInstaller = "E:\\AnotherTemp\\nsaABCD.tmp\\payload";
  assert.equal(bindCopyObservationPaths({ ...attempt, candidateRoot: selectedByInstaller,
    request: { ...attempt.request, candidate_root: selectedByInstaller } }).source, selectedByInstaller);
  const invalidPlugin = temp + "\\other.tmp\\payload";
  for (const invalid of [
    { candidateRoot: temp + "x\\nsm123A.tmp\\payload" },
    { candidateRoot: temp + "\\other\\nsm123A.tmp\\payload" },
    { candidateRoot: temp + "\\nsm123A.tmp\\payload:stream" },
    { candidateRoot: temp + "\\nsm123A.tmp\\..\\nsm456.tmp\\payload" },
    { candidateRoot: "\\\\server\\share\\nsm123A.tmp\\payload" },
    { candidateRoot: temp + "\\nsm123A.tmp\\Data" },
    { candidateRoot: invalidPlugin, request: { ...attempt.request, candidate_root: invalidPlugin } },
    { request: null },
    { request: { ...attempt.request, expected_build_id: "e".repeat(64) } },
    { request: { ...attempt.request, session_id: "e".repeat(64) } },
    { request: { ...attempt.request, backup_root: "D:\\Fixture\\Other" } },
    { journalPath: backup + "\\yichen-upgrade-" + "b".repeat(64) + "\\maintenance-journal.json" },
    { journalPath: backup + "\\yichen-upgrade-" + session + "\\other.json" },
    { sessionId: "../other" },
  ]) assert.equal(bindCopyObservationPaths({ ...attempt, ...invalid }), null);
});

test("copy observation uses a plain selected payload and treats truncated or linked objects as unknown", { skip: process.platform !== "win32" }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "yc-copy-observe-"));
  const plugin = join(root, "nsm123A.tmp"), payload = join(plugin, "payload"), linkTarget = join(root, "other");
  const ini = join(plugin, "update-progress-1.ini");
  t.after(async () => {
    await unlink(ini).catch(() => {});
    const item = await lstat(payload).catch(() => null);
    if (item?.isSymbolicLink()) await unlink(payload);
    else if (item?.isDirectory()) await rmdir(payload);
    for (const path of [plugin, linkTarget, root]) await rmdir(path);
  });
  await mkdir(plugin);
  await mkdir(payload);
  await mkdir(linkTarget);
  await writeFile(ini, progress({ tail: totals }), { flag: "wx" });
  const scope = bindCopyObservationPaths({ ...attempt, candidateRoot: payload,
    request: { ...attempt.request, candidate_root: payload } });
  const first = createCopyObservation(scope, expectation);
  await first.sample("preview_bound");
  assert.equal(first.receipt.records[0].native.counts.files, 7);
  await writeFile(ini, progress({ tail: totals }).subarray(0, 1024));
  const partial = createCopyObservation(scope, expectation);
  await partial.sample("preview_bound");
  assert.equal(partial.receipt.records[0].native.state, "transient");
  assert.equal(partial.receipt.status, "unknown");
  await writeFile(ini, progress({ tail: totals }));
  await rmdir(payload);
  await symlink(linkTarget, payload, "junction");
  const linked = createCopyObservation(scope, expectation);
  await linked.sample("preview_bound");
  assert.equal(linked.receipt.records[0].native.state, "unknown");
  assert.equal(linked.receipt.records[0].source.state, "unknown");
  assert.equal(linked.receipt.status, "unknown");
});

test("copy progress preserves native source and completed counts only in staging", () => {
  assert.deepEqual(parseCopyProgress(progress({ tail: totals })), {
    state: "observed", stage: "staging", elapsed_ms: 20, counts: { files: 7, bytes: 800, completed: false },
  });
  assert.equal(parseCopyProgress(progress({ tail: totals + completed })).counts.completed, true);
  assert.equal(parseCopyProgress(progress({ stage: "backing_up", tail: totals + completed })).counts, null);
  assert.equal(parseCopyProgress(progress()).counts, null);
  for (const partial of [
    progress().subarray(0, 1024),
    progress({ tail: "counts_scope=current_copy_tree\r\nfiles_total=7\r\n" }),
    progress({ tail: totals + "files_done=7\r\n" }),
    progress({ tail: totals + "files_done=7\r\nbytes_done=801\r\n" }),
    progress({ tail: totals + "files_total=8\r\n" }),
  ]) assert.deepEqual(parseCopyProgress(partial), { state: "transient", reason: "progress_incomplete_or_changing" });
});

test("copy observation records only changed evidence, not a deletion or upgrade verdict", async () => {
  const scope = bindCopyObservationPaths(attempt);
  let now = 0, native = progress({ stage: "waiting_for_cold_stop" }), sourcePresent = true;
  const probes = [];
  const observer = createCopyObservation(scope, expectation, {
    clock: () => now,
    progress: async () => parseCopyProgress(native),
    sentinels: async (root, entries) => {
      probes.push(root);
      assert.ok(entries.every(({ name }) => name.startsWith("README") || name.startsWith("runtime/file-worker/")));
      return { state: root === scope.source && sourcePresent ? "sampled" : "not_found_at_sample" };
    },
  });
  assert.equal(expectation.minimum_copy_files, 8);
  await observer.sample("preview_bound");
  await observer.sample("baseline_closed");
  assert.ok(probes.every((name) => name === scope.source));
  now += 6000; native = progress({ tail: totals }); sourcePresent = false;
  await observer.sample("poll");
  assert.equal(observer.receipt.records.at(-1).source_count_short_in_native_snapshot, true);
  assert.equal(observer.receipt.records.at(-1).source.state, "not_found_at_sample");
  assert.equal(observer.receipt.records.at(-1).stage, null);
  const recorded = observer.receipt.records.length;
  now += 6000; native = progress({ elapsed: 500, tail: totals });
  await observer.sample("poll");
  assert.equal(observer.receipt.records.length, recorded);
  now += 1000; native = progress({ tail: totals + "files_done=7\r\n" });
  await observer.sample("poll");
  assert.equal(observer.receipt.records.at(-1).native.state, "transient");
  assert.equal(observer.receipt.records.at(-1).source_count_short_in_native_snapshot, null);
  now += 1000; native = progress({ tail: totals + completed });
  await observer.sample("poll");
  assert.equal(observer.receipt.records.at(-1).stage.state, "not_found_at_sample");
  await observer.sample("result_visible");
  assert.equal(observer.receipt.status, "recorded");
  assert.equal(observer.receipt.records.at(-1).source, null, "terminal Temp cleanup cannot be reported as a source loss");
  assert.equal(Object.hasOwn(observer.receipt, "verdict"), false);
});

test("unbound, truncated or timed-out copy observations stay unknown without forcing another probe", async () => {
  let reads = 0;
  const scope = bindCopyObservationPaths(attempt);
  const rejected = createCopyObservation(null, expectation, { progress: () => { reads++; } });
  await rejected.sample("preview_bound");
  assert.equal(rejected.receipt.status, "unknown");
  assert.equal(reads, 0);
  const timed = createCopyObservation(scope, expectation, {
    progress: () => { reads++; return new Promise(() => {}); }, timeoutMs: 5,
  });
  await timed.sample("preview_bound");
  await timed.sample("result_visible");
  assert.equal(timed.receipt.reason, "observation_io_incomplete");
  assert.equal(reads, 1);

  let now = 0, flip = false;
  const capped = createCopyObservation(scope, expectation, {
    clock: () => now,
    progress: async () => { flip = !flip; return { state: flip ? "transient" : "unknown" }; },
    sentinels: async () => ({ state: "sampled" }),
  });
  for (let index = 0; index < 40; index++) { now += 1000; await capped.sample("poll"); }
  assert.equal(capped.receipt.records.length, capped.receipt.max_records);
  assert.equal(capped.receipt.status, "unknown");
  assert.equal(capped.receipt.reason, "observation_record_limit");
});

test("opt-in copy observation leaves the original installer environment unchanged and keeps its one-attempt guard", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "yc-copy-observe-"));
  const executable = join(root, "inert-installer.exe"), metadata = executable + ".json";
  const launch = join(root, "fixture-update.launch.json");
  t.after(async () => {
    for (const file of [launch, metadata, executable]) await unlink(file).catch(() => {});
    await rmdir(root);
  });
  await writeFile(executable, "inert installer fixture", { flag: "wx" });
  await writeFile(metadata, "{}", { flag: "wx" });
  const originalEnv = { Temp: "original-temp", tMp: "original-tmp", PATH: "fixture", YICHEN_VERIFY_UPDATE_COPY: "1" };
  const launches = [];
  const context = {
    paths: { workspace: root, root, installer: executable, installation: join(root, "baseline"),
      backup: join(root, "backup"), receipt: join(root, "preview.json"), result: join(root, "result.json") },
    expected: { buildId: build },
    copyObservation: { expectation },
    installerEligibility: { status: "passed", candidate_build_id: build },
    report: { counters: { original_update_attempts: 0 }, processes: [], installer_declaration: {} },
    environment: () => ({ ...originalEnv }),
    native: { startOwned(path, args, { env }) {
      launches.push({ path, args, env });
      return { row: { pid: 123, executable: path }, exit: new Promise(() => {}), completion: new Promise(() => {}) };
    } },
  };
  await startObservedUpdateInstaller(context, "fixture-update");
  assert.deepEqual(launches[0].env, originalEnv);
  assert.deepEqual(launches[0].args.slice(0, 2), ["/S", "/UPDATE"]);
  assert.equal(Object.hasOwn(JSON.parse(await readFile(launch, "utf8")), "copy_observation_temporary_root"), false);
  assert.equal(context.report.counters.original_update_attempts, 1);
  await assert.rejects(startObservedUpdateInstaller(context, "second"), /already_attempted_no_replay/);
  assert.equal(launches.length, 1);
});

test("copy observation cannot turn the original blocked result into a commit", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "yc-copy-result-"));
  const result = join(root, "result.json"), journalPath = join(root, "unopened-journal.json");
  t.after(async () => { await unlink(result); await rmdir(root); });
  const baselineBuildId = "c".repeat(64), exit = { code: 2, signal: null };
  await writeFile(result, JSON.stringify({ schema_version: 1, outcome: "blocked", phase: "blocked",
    current_build_id: baselineBuildId, candidate_build_id: build, session_id: session,
    journal_path: journalPath, error_code: "maintenance.program_tree_not_exact" }), { flag: "wx" });
  const report = { counters: { path_lstat_calls: 0, path_realpath_calls: 0, json_reads: 0 },
    copy_observation: { status: "recorded", records: [{ native: { counts: { completed: true } } }] } };
  const phases = [];
  const context = {
    prepared: true, phase: "baseline_closed_waiting_commit", paths: { result }, report, journalPath,
    locator: { session_id: session, journal_path: journalPath }, expected: { baselineBuildId, buildId: build },
    update: { row: { exit }, exit: Promise.resolve(exit) },
    copyObservation: { observer: { async sample(phase) { phases.push(phase); } } },
    async check(_name, action) { return action(); },
  };
  await assert.rejects(observeCommit(context), /internal_update\.installer_not_plain_committed/);
  assert.deepEqual(phases, ["result_visible"]);
  assert.equal(report.installer_noncommitted_result.error_code, "maintenance.program_tree_not_exact");
  assert.equal(report.installer_noncommitted_result.accepted_as_committed, false);
  assert.equal(report.commit, undefined);
});
