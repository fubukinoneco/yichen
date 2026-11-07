import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { createWriteStream } from "node:fs";
import { readFile, stat } from "node:fs/promises";
import { get } from "node:http";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { resolve, toNamespacedPath } from "node:path";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { readCurrentCandidateColdScope, selectCurrentCandidateProfile } from "./mainline-current-candidate-profile.mjs";

const require = createRequire(import.meta.url);
const runFile = promisify(execFile);
const readonlyObserverScript = fileURLToPath(new URL("./readonly-process-observer.ps1", import.meta.url));
export function assertNativePrerequisites() {
  return require.resolve(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
}
export const READONLY_COLD_PROBE_SCRIPT = `$ErrorActionPreference='Stop'\n& '${readonlyObserverScript.replaceAll("'", "''")}' -Mode Cold\n`;
export const systemPowerShell = "pwsh.exe";
export const delay = (ms) => new Promise((done) => setTimeout(done, ms));
export const pathKey = (path) => toNamespacedPath(resolve(path)).toLowerCase();
export async function exists(path) {
  try { await stat(path); return true; } catch (error) { if (error.code === "ENOENT") return false; throw error; }
}
export async function availablePort() {
  const server = createServer();
  await new Promise((done, reject) => server.once("error", reject).listen(0, "127.0.0.1", done));
  const port = server.address().port;
  await new Promise((done) => server.close(done));
  return port;
}
export function nativeEnvironment(data, profile, port) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith("YICHEN_DEV_") || key.startsWith("YICHEN_TEMPORARY_AUTH") || key === "YICHEN_AUTH_BYPASS") delete env[key];
  }
  return { ...env, YICHEN_DATA_ROOT: data, WEBVIEW2_USER_DATA_FOLDER: profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-debugging-address=127.0.0.1` };
}
export function startOwned(executable, args, options, evidence, label) {
  const child = spawn(executable, args, { ...options, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  return observeOwnedChild(child, executable, evidence, label);
}

// Observe an already owned child; output failure never grants authority to end it.
export function observeOwnedChild(child, executable, evidence, label, { createWriter = createWriteStream } = {}) {
  const row = { pid: child.pid, executable, started_at_utc: new Date().toISOString() };
  const facts = { schema_version: 1, kind: "owned_child_completion", pid: child.pid ?? null,
    child_exit: null, child_close: null, spawn_error: null, child_error: null, first_failure: null };
  const errorFact = (error, fallback) => ({ code: /^[A-Z0-9_]{1,64}$/.test(error?.code ?? "") ? error.code : fallback,
    observed_at: new Date().toISOString() });
  const fail = (stage, error) => { facts.first_failure ??= { stage, ...error }; };
  const snapshotCompletion = () => {
    const value = structuredClone(facts); const missing = [];
    if (!value.child_exit) missing.push("child_exit");
    if (!value.child_close) missing.push("child_close");
    for (const kind of ["stdout", "stderr"]) {
      const lane = value[kind];
      if (!lane?.readable_present) missing.push(`${kind}.readable`);
      if (!lane?.readable_end) missing.push(`${kind}.eof`);
      if (!lane?.readable_close) missing.push(`${kind}.readable_close`);
      if (!lane?.writer_present) missing.push(`${kind}.writer`);
      if (!lane?.writer_finish) missing.push(`${kind}.writer_finish`);
      if (!lane?.writer_close) missing.push(`${kind}.writer_close`);
    }
    value.missing_facts = missing;
    value.complete = missing.length === 0 && value.first_failure === null;
    value.timed_out = false;
    return value;
  };
  let acceptCompletion;
  const completion = new Promise((done) => { acceptCompletion = done; });
  const finishIfObserved = () => {
    if (facts.child_close && ["stdout", "stderr"].every((kind) => {
      const lane = facts[kind];
      return lane && (!lane.readable_present || lane.readable_close)
        && (!lane.writer_present || lane.writer_close);
    })) acceptCompletion(snapshotCompletion());
  };
  const exit = new Promise((done) => {
    child.once("exit", (code, signal) => {
      row.exit = { code, signal };
      facts.child_exit = { code, signal, observed_at: new Date().toISOString() };
      done(row.exit); finishIfObserved();
    });
    child.once("error", (error) => {
      const observed = errorFact(error, "CHILD_ERROR");
      if (!child.pid) { row.spawn_error = true; facts.spawn_error = observed; fail("spawn", observed); }
      else { facts.child_error = observed; fail("child", observed); }
      done({ code: null, signal: null, spawn_error: true }); finishIfObserved();
    });
  });
  child.once("close", (code, signal) => {
    facts.child_close = { code, signal, observed_at: new Date().toISOString() }; finishIfObserved();
  });
  const streams = ["stdout", "stderr"].map((kind) => {
    const input = child[kind];
    const lane = facts[kind] = { readable_present: !!input, readable_end: false, readable_close: false,
      readable_error: null, bytes_observed: 0, writer_present: false, writer_finish: false,
      writer_close: false, writer_error: null };
    let writer;
    const endWriter = () => {
      if (writer && !writer.destroyed && !writer.writableEnded) writer.end();
    };
    if (input) {
      input.on("data", (data) => { lane.bytes_observed += data.length; });
      input.once("end", () => { lane.readable_end = true; endWriter(); finishIfObserved(); });
      input.once("close", () => {
        lane.readable_close = true;
        if (!lane.readable_end && !lane.readable_error)
          fail(`${kind}.readable`, errorFact(null, "READABLE_CLOSED_WITHOUT_EOF"));
        endWriter(); finishIfObserved();
      });
      input.once("error", (error) => {
        lane.readable_error = errorFact(error, "READABLE_ERROR"); fail(`${kind}.readable`, lane.readable_error);
        endWriter(); finishIfObserved();
      });
    } else fail(`${kind}.readable`, errorFact(null, "READABLE_UNAVAILABLE"));
    try {
      writer = createWriter(resolve(evidence, `${label}.${kind}.log`), { flags: "wx" });
      lane.writer_present = true;
      writer.once("finish", () => { lane.writer_finish = true; finishIfObserved(); });
      writer.once("error", (error) => {
        lane.writer_error = errorFact(error, "WRITER_ERROR"); fail(`${kind}.writer`, lane.writer_error);
        input?.unpipe(writer); input?.resume(); finishIfObserved();
      });
      writer.once("close", () => {
        lane.writer_close = true;
        if (!lane.writer_finish && !lane.writer_error)
          fail(`${kind}.writer`, errorFact(null, "WRITER_CLOSED_WITHOUT_FINISH"));
        input?.unpipe(writer); input?.resume(); finishIfObserved();
      });
      if (input) input.pipe(writer, { end: false }); else endWriter();
    } catch (error) {
      lane.writer_error = errorFact(error, "WRITER_UNAVAILABLE"); fail(`${kind}.writer`, lane.writer_error);
      input?.unpipe(writer); input?.resume(); endWriter();
    }
    return writer;
  });
  finishIfObserved();
  return { child, row, exit, streams, completion, snapshotCompletion };
}

export async function waitForOwnedCompletion(owned, { timeoutMs = 30_000 } = {}) {
  assert.ok(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 100_000, "Bounded output finalization required");
  if (!owned?.completion || typeof owned.snapshotCompletion !== "function") return {
    schema_version: 1, kind: "owned_child_completion", complete: false, timed_out: false,
    first_failure: null, missing_facts: ["owned_child_observation"] };
  let timer;
  try {
    return await Promise.race([owned.completion, new Promise((done) => {
      timer = setTimeout(() => done({ ...owned.snapshotCompletion(), timed_out: true }), timeoutMs);
    })]);
  } finally { clearTimeout(timer); }
}
export function selectNativePage(pages, expectedAppUrl) {
  if (expectedAppUrl === undefined) return pages[0] ?? null;
  assert.equal(expectedAppUrl, "http://tauri.localhost/", "Only the original application page may be selected explicitly");
  const matches = pages.filter((page) => page.url() === expectedAppUrl);
  assert.ok(matches.length <= 1, "Expected one unique original application page; never choose an ambiguous page");
  return matches[0] ?? null;
}
export async function connectNative(port, record, childRecord = null, expectedAppUrl) {
  let endpoint;
  const deadline = Date.now() + 90_000;
  while (Date.now() < deadline) {
    if (childRecord?.row.exit || childRecord?.row.spawn_error) throw new Error("Owned app ended before native readiness");
    try {
      endpoint = await new Promise((done, reject) => {
        get(`http://127.0.0.1:${port}/json/version`, { signal: AbortSignal.timeout(1000) }, (response) => {
          let body = "";
          response.setEncoding("utf8");
          response.on("data", (chunk) => { body += chunk; });
          response.on("error", reject);
          response.on("end", () => {
            try { done(JSON.parse(body).webSocketDebuggerUrl); } catch (error) { reject(error); }
          });
        }).on("error", reject);
      });
      if (endpoint) break;
    } catch { /* Only read-only endpoint readiness is retried. */ }
    await delay(500);
  }
  assert.ok(endpoint, "Owned WebView2 native endpoint unavailable");
  const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const browser = await chromium.connectOverCDP(endpoint, { timeout: 30_000 });
  let page = selectNativePage(browser.contexts().flatMap((context) => context.pages()), expectedAppUrl);
  const pageDeadline = Date.now() + 30_000;
  while (!page && expectedAppUrl !== undefined && Date.now() < pageDeadline) {
    if (childRecord?.row.exit || childRecord?.row.spawn_error) throw new Error("Owned app ended before original page readiness");
    await delay(250);
    page = selectNativePage(browser.contexts().flatMap((context) => context.pages()), expectedAppUrl);
  }
  assert.ok(page); await page.waitForFunction(() => typeof window.__TAURI_INTERNALS__?.invoke === "function", null, { timeout: 30_000 });
  return { browser, page, record, childRecord, exitRequested: false };
}
export async function invoke(peer, name, command, payload, { timeoutMs = 180_000 } = {}) {
  assert.ok(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 180_000, "Bounded native observation required");
  const request = { protocol_version: { major: 0, minor: 1 }, command_id: `upgrade-${randomBytes(8).toString("hex")}`,
    trace: { trace_id: randomBytes(16).toString("hex"), span_id: randomBytes(8).toString("hex") }, command, payload };
  const started = Date.now();
  const row = { command, command_id: request.command_id, trace_id: request.trace.trace_id,
    started_at_unix_ms: started, outcome: "unknown", stage: "submitted" };
  peer.record.commands ??= []; peer.record.commands.push(row);
  let timer; let timedOut = false;
  try {
    const pending = peer.page.evaluate(async ({ name, request }) => {
      try { return { response: await window.__TAURI_INTERNALS__.invoke(name, { request }) }; }
      catch (error) {
        const code = typeof error === "string" ? error : error?.message;
        return { rejected: true, code: typeof code === "string" && /^[a-z][a-z0-9_.]+$/.test(code) ? code : "test.native_rejection_unknown" };
      }
    }, { name, request });
    // A timeout is not cancellation. Observe the original call without replaying it or retaining its payload.
    const observed = pending.then((reply) => {
      if (timedOut) {
        const outcome = reply?.response?.outcome;
        row.late_result = { observed_at_unix_ms: Date.now(), elapsed_ms: Date.now() - started,
          command_binding_valid: reply?.response?.command_id === request.command_id,
          status: reply?.rejected ? "rejected" : ["succeeded", "failed"].includes(outcome?.status) ? outcome.status : "unknown",
          code: /^[a-z][a-z0-9_.]+$/.test(reply?.code ?? outcome?.error?.code ?? "")
            ? reply?.code ?? outcome.error.code : null };
        row.stage = "late_result_observed";
        Promise.resolve(peer.persistObservation?.()).catch(() => { row.observation_persist_failed = true; });
      }
      return reply;
    }, (error) => {
      if (timedOut) {
        row.late_result = { observed_at_unix_ms: Date.now(), elapsed_ms: Date.now() - started,
          status: "transport_unknown", command_binding_valid: false };
        row.stage = "late_transport_observed";
        Promise.resolve(peer.persistObservation?.()).catch(() => { row.observation_persist_failed = true; });
      }
      throw error;
    });
    const reply = await Promise.race([observed, new Promise((_, reject) => {
      timer = setTimeout(() => { timedOut = true; row.stage = "timed_out_unknown";
        row.code = "test.native_outcome_unknown"; reject(new Error(row.code)); }, timeoutMs);
    })]);
    if (reply.rejected) { row.outcome = "rejected"; row.code = reply.code; throw new Error(); }
    assert.equal(reply.response.command_id, request.command_id);
    row.outcome = reply.response.outcome.status; row.stage = "completed";
    if (row.outcome !== "succeeded") { row.code = reply.response.outcome.error.code; throw new Error(); }
    return reply.response.outcome.data;
  } catch {
    const error = new Error(`${command}: ${row.code ?? "test.native_transport_or_unknown"}`);
    error.semantic = ["failed", "rejected"].includes(row.outcome);
    error.commandBindingValid = row.stage === "completed"; throw error;
  } finally { clearTimeout(timer); row.elapsed_ms = Date.now() - started; }
}
export async function findOwnedProcess(executable) {
  const { stdout } = await runFile(systemPowerShell, ["-NoProfile", "-File", readonlyObserverScript, "-Mode", "Owned"],
    { env: { ...process.env, YICHEN_OBSERVER_EXPECTED_EXE: resolve(executable) }, windowsHide: true, timeout: 15_000 });
  const rows = JSON.parse(stdout.replace(/^\uFEFF/, ""));
  assert.ok(Array.isArray(rows), "Owned process inventory must be explicit; unavailable is not absence");
  assert.equal(rows.length, 1, "Expected exactly one observed owned active process; unknown is not absence");
  assert.ok(Number.isSafeInteger(rows[0].pid) && rows[0].pid > 0
    && pathKey(rows[0].executable) === pathKey(executable) && /^[0-9]+$/.test(rows[0].creation_ticks_utc),
  "Owned process PID, image and creation ticks must remain exact");
  return rows[0];
}
export async function observeScopedCold({ installation, data, oldWebview, extraOwnedWebviews = [], allowUninitializedPostgres = false,
  ownedWebviewProfile, currentCandidateCycle } = {}) {
  assert.equal(typeof allowUninitializedPostgres, "boolean");
  assert.ok(currentCandidateCycle == null || ownedWebviewProfile !== undefined, "Cycle metadata requires the exact current-candidate profile");
  let profileScope;
  if (ownedWebviewProfile !== undefined) {
    assert.ok(selectCurrentCandidateProfile(ownedWebviewProfile), "Exact current-candidate profile kind required");
    assert.equal(allowUninitializedPostgres, false, "Reviewed current Host requires its initialized original cluster");
    profileScope = await readCurrentCandidateColdScope({ installation, data, oldWebview, extraOwnedWebviews, ownedWebviewProfile, currentCandidateCycle });
  } else assert.ok(Array.isArray(extraOwnedWebviews) && extraOwnedWebviews.length <= 2
    && extraOwnedWebviews.every((path) => typeof path === "string" && path.length > 0),
  "Additional WebView roots must be an explicit bounded array from reviewed control evidence");
  const { stdout } = await runFile(systemPowerShell, ["-NoProfile", "-File", readonlyObserverScript, "-Mode", "Cold",
    ...(allowUninitializedPostgres ? ["-AllowUninitializedPostgres"] : [])], {
    env: { ...process.env, YICHEN_SYNTHETIC_PROBE_INSTALLATION: resolve(installation),
      YICHEN_SYNTHETIC_PROBE_DATA: resolve(data), YICHEN_SYNTHETIC_PROBE_OLD_WEBVIEW: resolve(oldWebview),
      YICHEN_SYNTHETIC_PROBE_EXTRA_OWNED_WEBVIEWS: JSON.stringify(extraOwnedWebviews.map((path) => resolve(path))),
      YICHEN_SYNTHETIC_PROBE_OWNED_WEBVIEW_PROFILE: ownedWebviewProfile ?? "",
      YICHEN_SYNTHETIC_PROBE_CURRENT_CANDIDATE_CYCLE: currentCandidateCycle?.kind ?? "" },
    windowsHide: true, timeout: 20_000, maxBuffer: 2 * 1024 * 1024,
  });
  const value = JSON.parse(stdout.replace(/^\uFEFF/, ""));
  assert.ok(value?.schema_version === 1 && value.provider === "win32_toolhelp_readonly_v1"
    && value.inventory_scope === "toolhelp_pid_parent_name_snapshot_only"
    && typeof value.inventory_complete === "boolean" && typeof value.scope_classification_complete === "boolean"
    && Array.isArray(value.processes) && Array.isArray(value.unresolved_relevant_processes)
    && value.owned_process_observer_preflight?.supported === true && value.late_readiness_supported === false,
  "Explicit read-only process provider and normal-spawn observer support are required before launch");
  const profiles = [...new Set([oldWebview, ...extraOwnedWebviews].map(pathKey))];
  assert.ok(Array.isArray(value.owned_webview_roots) && value.owned_webview_roots.length === profiles.length
    && profiles.every((profile) => value.owned_webview_roots.some((path) => pathKey(path) === profile)),
  "Cold proof must retain every explicit historical and preceding owned WebView root");
  if (ownedWebviewProfile !== undefined) assert.ok(value.reviewed_owned_webview_profile === ownedWebviewProfile
    && value.owned_webview_profile_scope === profileScope, "Exact current-candidate cold profile binding required");
  if (currentCandidateCycle) assert.equal(value.reviewed_current_candidate_cycle, currentCandidateCycle.kind);
  return value;
}
export async function normalExit(peer, evidence, label, observed = null, beforeConfirm = null) {
  assert.equal(peer.exitRequested, false, "Unknown exit is never replayed");
  if (peer.childRecord) assert.equal(peer.childRecord.row.exit, undefined, "Unexpected early owned app exit");
  let watcher;
  let resultFile;
  if (!peer.childRecord) {
    assert.ok(observed);
    const ready = resolve(evidence, `${label}.watch-ready.json`);
    resultFile = resolve(evidence, `${label}.watch-result.json`);
    watcher = startOwned(systemPowerShell, ["-NoProfile", "-File", fileURLToPath(new URL("./observe-owned-exit.ps1", import.meta.url)),
      "-ProcessId", String(observed.pid), "-ExpectedExecutable", observed.executable, "-ExpectedStartTicks", observed.creation_ticks_utc,
      "-ReadyFile", ready, "-ResultFile", resultFile], {}, evidence, `${label}-observer`);
    const deadline = Date.now() + 10_000;
    while (!(await exists(ready)) && Date.now() < deadline) {
      assert.equal(watcher.row.exit, undefined, "Owned exit observer failed to pin process"); await delay(100);
    }
    assert.ok(await exists(ready), "Process was not pinned before exit confirmation");
  }
  let plan;
  try { plan = await invoke(peer, "desktop_exit_plan", "desktop.exit_plan", {}); }
  catch (error) {
    if (error.semantic === true && error.commandBindingValid === true) error.normalExitNotDispatched = true;
    throw error;
  }
  peer.exitRequested = true;
  await beforeConfirm?.();
  const ack = invoke(peer, "desktop_exit_confirm", "desktop.exit_confirm", { confirmation: plan.confirmation })
    .then((result) => ({ kind: "acknowledged", accepted: result.accepted })).catch((error) => ({ kind: error.semantic ? "semantic_refusal" : "unknown_transport" }));
  let timer;
  const exit = await Promise.race([(peer.childRecord ?? watcher).exit,
    new Promise((done) => { timer = setTimeout(() => done({ timed_out: true }), 100_000); })]);
  clearTimeout(timer);
  assert.equal(exit.timed_out, undefined, "Exit outcome unknown; no force-kill or replay");
  assert.equal(exit.code, 0); assert.equal(exit.signal, null);
  await peer.browser.close();
  const acknowledgement = await ack;
  assert.notEqual(acknowledgement.kind, "semantic_refusal");
  if (acknowledgement.kind === "acknowledged") assert.equal(acknowledgement.accepted, true);
  if (watcher) {
    const observation = JSON.parse(await readFile(resultFile, "utf8"));
    assert.equal(observation.status, "exited"); assert.equal(observation.natural_exit_code, 0);
    peer.record.natural_exit = observation;
  } else peer.record.natural_exit = exit;
  peer.record.exit_acknowledgement = acknowledgement;
}
