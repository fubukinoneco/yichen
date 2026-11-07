import assert from "node:assert/strict";
import { constants } from "node:fs";
import { copyFile, lstat, mkdir, realpath, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { basename, dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import * as native from "./native-session.mjs";
import { attachCommandJournal, childEnvironment } from "./mainline-two-client.mjs";
import { appendFileSync } from "node:fs";

const FLAGS = { "--installation": "installation", "--executable": "executable", "--evidence": "evidence",
  "--beichen-runtime": "beichen", "--postgres-runtime": "postgres", "--workbench-runtime": "workbench",
  "--playwright-package": "playwright" };
const need = (condition, code) => assert.ok(condition, `runtime_channel_startup.${code}`);
const within = (parent, child) => { const value = relative(parent, child); return value === "" || (!isAbsolute(value) && value !== ".." && !value.startsWith(`..${sep}`)); };

export function parseArguments(args) {
  const options = {};
  need(args.length === Object.keys(FLAGS).length * 2, "explicit_arguments_required");
  for (let index = 0; index < args.length; index += 2) {
    const key = FLAGS[args[index]], value = args[index + 1];
    need(key && !Object.hasOwn(options, key) && typeof value === "string" && isAbsolute(value), "invalid_or_duplicate_argument");
    options[key] = resolve(value);
  }
  need(Object.keys(options).length === Object.keys(FLAGS).length, "explicit_arguments_required");
  need(/\.exe$/i.test(options.executable), "desktop_executable_required");
  for (const key of ["installation", "executable", "beichen", "postgres", "workbench", "playwright"]) {
    need(!within(options[key], options.evidence) && !within(options.evidence, options[key]), "evidence_input_overlap");
  }
  need(!within(options.installation, options.executable), "new_executable_must_be_external_input");
  return options;
}

async function ordinary(path, kind) {
  const info = await lstat(path);
  need(!info.isSymbolicLink() && (kind === "directory" ? info.isDirectory() : info.isFile()), "ordinary_input_required");
  // Reject linked ancestors as well as linked leaves before any fixture write.
  for (let cursor = dirname(path); dirname(cursor) !== cursor; cursor = dirname(cursor)) {
    need(!(await lstat(cursor)).isSymbolicLink(), "linked_ancestor_refused");
  }
  need(native.pathKey(await realpath(path)) === native.pathKey(path), "redirected_input_refused");
}

async function absent(path) {
  try { await lstat(path); return false; } catch (error) { if (error.code === "ENOENT") return true; throw error; }
}

export async function prepareFixture(options, filesystem = { ordinary, absent, mkdir, writeFile, copyFile }) {
  await filesystem.ordinary(options.installation, "directory");
  for (const key of ["executable", "playwright"]) await filesystem.ordinary(options[key], "file");
  for (const key of ["beichen", "postgres", "workbench"]) await filesystem.ordinary(options[key], "directory");
  await filesystem.ordinary(dirname(options.evidence), "directory");
  need(await filesystem.absent(options.evidence), "fresh_evidence_required");
  // resolve_startup uses the executable parent. Activated installations cannot accept a fresh data authority.
  need(basename(dirname(options.installation)).toLowerCase() !== "releases", "version_slot_refused");
  for (const name of ["active-release.json", "active-release.next.json", "releases"]) {
    need(await filesystem.absent(resolve(options.installation, name)), "activated_installation_refused");
  }
  await filesystem.mkdir(options.evidence);
  await filesystem.writeFile(resolve(options.evidence, "inputs.json"), JSON.stringify({ schema_version: 1, ...options,
    executable_provenance: "Caller-selected new feature-off Desktop build; build features are not inferred from filename",
    resolver_evidence: "apps/yichen-maintenance/src/activation.rs resolve_startup: executable.parent; unactivated fixture only",
    copies: "Only supplied Desktop executable; no OCR, PostgreSQL or runtime copy", automatic_cleanup: false }, null, 2) + "\n", { flag: "wx" });
  const peer = { installation: options.installation, directory: options.evidence,
    executable: resolve(options.installation, `yichen-runtime-channel-startup-${randomUUID()}.exe`),
    dataRoot: resolve(options.evidence, "data"), profile: resolve(options.evidence, "webview"), temp: resolve(options.evidence, "temp") };
  try {
    for (const path of [peer.dataRoot, peer.profile, peer.temp]) await filesystem.mkdir(path);
    await filesystem.copyFile(options.executable, peer.executable, constants.COPYFILE_EXCL);
  } catch (error) {
    await filesystem.writeFile(resolve(options.evidence, "report.json"), JSON.stringify({ schema_version: 1,
      kind: "runtime_channel_startup", status: "HOLD", stage: "fixture_preparation", failure: error.message,
      executable: peer.executable, app_started: false, commands: [], output_completion: null,
      automatic_cleanup: false, original_inputs_preserved: true }, null, 2) + "\n", { flag: "wx" });
    throw error;
  }
  return peer;
}

// Injectable lifecycle keeps unit tests entirely outside the App/browser/process boundary.
export async function observeStartup(peer, plan, report, ports) {
  let owned, session;
  try {
    const port = await ports.availablePort();
    report.debug_endpoint = { host: "127.0.0.1", port, app_url: "http://tauri.localhost/" };
    report.launch = { executable: peer.executable, args: [], cwd: peer.installation };
    owned = ports.startOwned(peer.executable, [], { cwd: peer.installation, env: childEnvironment(plan, peer, port) }, peer.directory, "app");
    report.process = owned.row;
    await ports.persist("owned_launch");
    session = await ports.connectNative(port, report, owned, "http://tauri.localhost/");
    session.persistObservation = () => ports.persist("late_original_native_observation");
    const health = await ports.invoke(session, "desktop_bootstrap_health", "desktop.bootstrap_health", {});
    report.health = health;
    report.webview_version_evidence = { selected: health.webview2_version, controller_observed: null,
      limitation: "Bootstrap health reports the selected runtime version, not the controller's observed version" };
    need(health.status === "ready" && typeof health.webview2_version === "string" && health.webview2_version.length > 0, "health_not_ready");
    await ports.persist("bootstrap_health_observed");
    report.normal_exit_attempted = true;
    await ports.normalExit(session, peer.directory, "normal-exit");
    report.normal_exit_observed = true;
  } catch (error) {
    report.status = "HOLD";
    report.failure = { stage: report.normal_exit_attempted ? "normal_exit" : session ? "bootstrap_health" : owned ? "native_connect" : "launch",
      message: error.message, original_submission_preserved: true, replay: false };
    await ports.persist("failure_retained_no_replay");
  } finally {
    if (session && !report.normal_exit_attempted) {
      report.normal_exit_attempted = true;
      try {
        await ports.normalExit(session, peer.directory, "normal-exit");
        report.normal_exit_observed = true;
      } catch (error) {
        const failure = { stage: "normal_exit", message: error.message, original_submission_preserved: true, replay: false };
        if (report.failure) report.normal_exit_failure = failure;
        else report.failure = failure;
        report.status = "HOLD";
      }
    }
    if (owned) {
      report.output_completion = await ports.waitForOwnedCompletion(owned, { timeoutMs: 30_000 });
      const completion = report.output_completion;
      report.status = !report.failure && report.normal_exit_observed && completion.complete && completion.child_exit?.code === 0
        && completion.child_exit?.signal === null ? "passed" : "HOLD";
    }
    await ports.persist("owned_output_observation_complete");
  }
  return report;
}

export async function runRuntimeChannelStartup(options) {
  need(process.platform === "win32", "windows_required");
  // Validate programmatic callers with the exact same bounded CLI contract.
  options = parseArguments(Object.entries(FLAGS).flatMap(([flag, key]) => [flag, options[key]]));
  process.env.YICHEN_PLAYWRIGHT_PACKAGE = options.playwright;
  native.assertNativePrerequisites();
  const peer = await prepareFixture(options);
  const report = { schema_version: 1, kind: "runtime_channel_startup", status: "running", root: options.evidence,
    executable: peer.executable, data_root: peer.dataRoot, profile: peer.profile, temp: peer.temp, commands: [],
    restrictions: { identity_commands: false, credentials: false, initialization: false, business_retries: 0,
      force_termination: false, automatic_cleanup: false },
    limitations: ["Startup-only native health and normal exit; not identity initialization or chart/component acceptance.",
      "Unknown preserves original process/output observation handles; no timeout authorizes force termination."] };
  attachCommandJournal({ label: "runtime-startup", record: report }, (row) => appendFileSync(resolve(options.evidence, "commands.jsonl"), JSON.stringify(row) + "\n"));
  let tail = Promise.resolve();
  const persist = (stage) => {
    appendFileSync(resolve(options.evidence, "events.jsonl"), JSON.stringify({ stage, at: new Date().toISOString() }) + "\n");
    const snapshot = JSON.stringify(report, null, 2) + "\n";
    tail = tail.then(() => writeFile(resolve(options.evidence, "report.json"), snapshot));
    return tail;
  };
  await persist("prepared_no_app_started");
  const plan = { runtime_roots: Object.fromEntries(["beichen", "postgres", "workbench"].map((key) => [key, { path: options[key] }])) };
  return observeStartup(peer, plan, report, { ...native, persist });
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    const report = await runRuntimeChannelStartup(parseArguments(process.argv.slice(2)));
    console.log(JSON.stringify({ status: report.status, report: resolve(report.root, "report.json") }));
    process.exitCode = report.status === "passed" ? 0 : 2;
  } catch (error) {
    console.error(error.message);
    process.exitCode = 2;
  }
}
