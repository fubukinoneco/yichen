import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, readdir, rm } from "node:fs/promises";
import { join, parse, relative, resolve, sep, toNamespacedPath } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { invokeOwnerLocalFiles, LOCAL_FILES_LIMITS, loadLocalFilesRuntime, runOwnerStage } from "./isolated-owner-stages-20261104.mjs";
import { description, runStage } from "./isolated-live-acceptance-20261104.mjs";

const workspace = fileURLToPath(new URL("../../", import.meta.url));
const hash = (value) => createHash("sha256").update(value).digest("hex");
const sibling = "UNRELATED_SIBLING_NAME_MUST_NOT_EXPORT";
function pageWith(invoke) {
  return { evaluate: (callback, input) => vm.runInNewContext(`(${callback.toString()})(input)`,
    { window: { __TAURI_INTERNALS__: { invoke } }, input, ArrayBuffer, Uint8Array }) };
}

async function fixture(t, options = {}) {
  const outer = await mkdtemp(join(workspace, ".validation/isolated-local-files-unit-"));
  t.after(async () => { assert.ok(resolve(outer).startsWith(resolve(workspace, ".validation") + sep)); await rm(outer, { recursive: true }); });
  const root = join(outer, "beichen-live-20261104-local-unit"); await mkdir(root);
  const paths = { root, inputs: join(root, "inputs"), data: join(root, "data"), installation: join(root, "inert-program-not-executed") };
  await mkdir(paths.inputs); await mkdir(paths.data);
  const identity = { session_kind: "formal_device", person_id: "a".repeat(64), device_id: "b".repeat(32), personal_workspace_id: "c".repeat(32) };
  const report = { kind: "isolated_live_acceptance_20261104", initial_data_empty: true, identity, tasks: [], commands: [], stages: [] };
  const context = { paths, report, secrets: new Set(), persist: async () => {} };
  let generation = 1, depth = -1, selected, windowKey, previewCalls = 0;
  const calls = [];
  const lease = () => ({ view_ref: "d".repeat(64), page_generation: generation });
  const route = () => [...relative(parse(paths.inputs).root, paths.inputs).split(sep), report.owner_acceptance["local-files-owner"].fixture.directory_name];
  const entry = (name, kind) => ({ entry_ref: hash(`${name}:${kind}:${generation}`), display_name: name, kind,
    revision: hash(`revision:${name}:${generation}`), byte_length: kind === "directory" ? null : report.owner_acceptance["local-files-owner"].fixture.bytes,
    allowed_actions: kind === "directory" ? ["list"] : ["read_preview"],
    display_selector: Buffer.from(`${name}:${generation}`).toString("hex") + "." + hash(`${name}:${generation}`) });
  const currentDirectory = () => entry(depth === 0 ? parse(paths.inputs).root : route()[depth - 1], "directory");
  // These are unit-only raw IPC replies. They are not saved as native acceptance evidence.
  const invoke = async (command, args) => {
    calls.push({ command, args: structuredClone(args) });
    assert.equal(Object.hasOwn(args, "request") && Object.hasOwn(args.request ?? {}, "command"), false);
    assert.equal(Object.hasOwn(args, "actor"), false); assert.equal(Object.hasOwn(args, "path"), false);
    if (command === "local_files_view_open") { windowKey = args.windowKey; return lease(); }
    if (command === "local_files_window_close") { assert.equal(args.windowKey, windowKey); return; }
    assert.deepEqual(args.view, lease());
    if (command === "local_files_view_home") { generation++; depth = -1; return lease(); }
    if (command === "local_files_view_close") return;
    if (command === "local_files_roots") {
      const roots = [
      { root_id: "observed-A-choice-never-entered", label: "A:\\", kind: "logical_drive", availability: "unchecked", security_generation: 0, entry_ref: null, supported_actions: [] },
      { root_id: "observed-I-choice", label: "I:\\", kind: options.rootKind ?? "logical_drive", availability: options.rootAvailability ?? "unchecked", security_generation: 0, entry_ref: null, supported_actions: [] },
      ];
      if (options.missingRoot) return roots.slice(0, 1);
      if (options.duplicateRoot) roots.push({ ...roots[1], root_id: "ambiguous-I-choice" });
      return roots;
    }
    if (command === "local_files_enter_root") {
      assert.equal(args.rootId, "observed-I-choice");
      if (options.denyEnter) throw "local_files.denied";
      depth = 0; return currentDirectory();
    }
    if (command === "local_files_list") {
      assert.equal(args.request.directory_ref, currentDirectory().entry_ref); assert.equal(args.request.page_size, LOCAL_FILES_LIMITS.page_size);
      if (options.cursorCycle) return { directory_ref: args.request.directory_ref, revision: "unit-stable-page", entries: [], next_cursor: "e".repeat(64) };
      selected = depth < route().length ? entry(route()[depth], "directory") : entry("ok.txt", "file");
      return { directory_ref: args.request.directory_ref, revision: `unit-page-${depth}-${generation}`,
        entries: depth < route().length ? [entry(sibling, "file"), selected] : [selected], next_cursor: null };
    }
    if (command === "local_files_qualify") {
      assert.deepEqual(args.request.selectors, [selected.display_selector]);
      return options.denyQualify ? [{ status: "denied", display_selector: selected.display_selector }]
        : [{ status: "qualified", observed_revision: hash("unit-signed-observation"), entry: selected }];
    }
    if (command === "local_files_view_navigate" || command === "local_files_view_navigate_display") {
      if (command === "local_files_view_navigate") assert.equal(args.directoryRef, selected.entry_ref);
      else assert.equal(args.selector, selected.display_selector);
      generation += options.badGeneration ? 2 : 1; depth++; return { view: lease(), directory: currentDirectory() };
    }
    if (command === "local_files_view_refresh" || command === "local_files_view_parent") {
      generation++; if (command === "local_files_view_parent") depth--; return { view: lease(), directory: currentDirectory() };
    }
    assert.equal(command, "local_files_read_preview"); assert.equal(depth, route().length);
    assert.equal(args.entryRef, selected.entry_ref); assert.equal(args.expectedRevision, selected.revision);
    assert.equal(args.maxBytes, LOCAL_FILES_LIMITS.preview_bytes); previewCalls++;
    const bytes = await readFile(join(paths.inputs, route().at(-1), "ok.txt"));
    return options.badPreview ? Buffer.from("wrong synthetic bytes") : bytes;
  };
  context.peer = { page: pageWith(invoke) };
  const ports = { call: async (name) => {
    if (name === "identity_auth_status") return { ...identity, phase: "authenticated" };
    assert.equal(name, "desktop_version_maintenance"); return { data_root: options.badData ? join(root, "wrong-data")
      : options.extendedData ? toNamespacedPath(paths.data) : paths.data, program_root: paths.installation };
  }, localFiles: (command, args, limits) => invokeOwnerLocalFiles(context, command, args, limits), loadLocalFiles: loadLocalFilesRuntime };
  return { context, ports, calls, previewCalls: () => previewCalls };
}

test("native extended Data spelling preserves exact local-files owner binding", async (t) => {
  const f = await fixture(t, { extendedData: true });
  const result = await runOwnerStage(f.context, "local-files-owner", f.ports);
  assert.equal(result.exact_synthetic_preview, true);
  assert.equal(f.previewCalls(), 1);
});

test("the opt-in local-files stage uses the actual native runtime, one fresh fixture and raw owner navigation only", async (t) => {
  const f = await fixture(t), result = await runOwnerStage(f.context, "local-files-owner", f.ports);
  assert.equal(result.exact_synthetic_preview, true); assert.equal(f.previewCalls(), 1);
  const record = f.context.report.owner_acceptance["local-files-owner"];
  assert.equal(record.roots.selected_kind, "logical_drive");
  assert.equal(record.roots.selected_availability, "unchecked");
  const bytes = await readFile(join(f.context.paths.inputs, result.fixture_directory, "ok.txt"));
  assert.equal(record.preview.sha256, hash(bytes)); assert.equal(record.status, "passed"); assert.equal(record.model_calls_dispatched, 0);
  assert.ok(record.native_calls <= LOCAL_FILES_LIMITS.native_calls); assert.ok(record.pages.length <= LOCAL_FILES_LIMITS.pages_total);
  assert.deepEqual(new Set(record.navigation_generations.map((row) => row.operation)), new Set(["navigate", "refresh", "parent", "navigate_display"]));
  assert.ok(record.navigation_generations.every((row) => row.after === row.before + 1));
  assert.equal(record.qualifications, 3);
  assert.equal(record.navigation_generations.filter((row) => row.operation === "navigate").length, 1);
  assert.ok(f.calls.some((row) => row.command === "local_files_view_home"));
  assert.ok(f.calls.at(-1).command === "local_files_window_close"); assert.equal(record.browse_resources_closed, true);
  const exported = JSON.stringify(f.context.report);
  assert.equal(exported.includes(sibling), false); assert.equal(exported.includes(bytes.toString()), false);
  assert.equal(exported.includes("display_selector"), false); assert.equal(exported.includes("A:\\"), false);
  const count = f.calls.length;
  await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports), /stage_already_attempted_no_replay/);
  assert.equal(f.calls.length, count); assert.equal((await readdir(f.context.paths.inputs)).length, 1);
});

test("wrong, missing, duplicate and unavailable drives stop before enter without choosing another root", async (t) => {
  for (const options of [{ rootKind: "local_volume" }, { rootKind: "network_share" }, { rootAvailability: "unavailable" },
    { missingRoot: true }, { duplicateRoot: true }]) {
    const f = await fixture(t, options);
    await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports), /local_files_i_choice_unavailable_no_grant_override/);
    assert.equal(f.calls.some((row) => row.command === "local_files_enter_root"), false);
    assert.equal(f.previewCalls(), 0);
    assert.equal(f.context.ownerHold, true);
  }
});

test("new Data binding, settled owner and exact ordinary inputs scope are required before any fixture write", async (t) => {
  for (const change of [
    (f) => { f.context.report.tasks.push({ stage: "submitted" }); },
    (f) => { f.context.paths.inputs = join(f.context.paths.root, "not-inputs"); },
    (f) => { f.context.report.initial_data_empty = false; },
    (f) => { f.context.unknown = true; },
  ]) {
    const f = await fixture(t); change(f);
    await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports));
    assert.equal(f.calls.length, 0); assert.equal(f.context.report.owner_acceptance["local-files-owner"].mutation_started, false);
    assert.equal((await readdir(join(f.context.paths.root, "inputs"))).length, 0);
  }
  const f = await fixture(t, { badData: true });
  await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports), /native_data_binding_changed/);
  assert.equal((await readdir(f.context.paths.inputs)).length, 0); assert.equal(f.calls.length, 0);
});

test("native denial, changed generations, bad preview and repeated cursor hold without grants, private reads or replay", async (t) => {
  for (const option of ["denyEnter", "denyQualify", "badGeneration", "badPreview", "cursorCycle"]) {
    const f = await fixture(t, { [option]: true });
    await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports));
    assert.equal(f.context.ownerHold, true); assert.equal(f.context.report.owner_acceptance["local-files-owner"].status, "failed");
    assert.equal(f.calls.some((row) => /mutate|publish|shortcut|bind|download/.test(row.command)), false);
    assert.equal(f.calls.filter((row) => row.command === "local_files_enter_root").length, 1);
    if (option !== "badPreview") assert.equal(f.previewCalls(), 0);
    if (option === "cursorCycle") assert.equal(f.calls.filter((row) => row.command === "local_files_list").length, 2);
    const before = f.calls.length;
    await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports), /stage_already_attempted_no_replay/);
    assert.equal(f.calls.length, before);
  }
});

test("an identity change at logical-view creation stops before any roots, ancestor metadata or preview", async (t) => {
  const f = await fixture(t); const call = f.ports.call; let authReads = 0;
  f.ports.call = async (...args) => {
    const reply = await call(...args);
    if (args[0] === "identity_auth_status" && ++authReads === 2) return { ...reply, person_id: "f".repeat(64) };
    return reply;
  };
  await assert.rejects(runOwnerStage(f.context, "local-files-owner", f.ports), /owner_identity_changed/);
  assert.deepEqual(f.calls.map((row) => row.command), ["local_files_view_open"]);
  assert.equal(f.previewCalls(), 0); assert.equal(f.context.ownerHold, true);
});

test("raw local file adapter rejects envelope, actor and mutation commands before native invocation", async () => {
  let calls = 0;
  const context = { report: {}, persist: async () => {}, peer: { page: { evaluate: async () => { calls++; } } } };
  for (const [command, args] of [["local_files_mutate", {}], ["constructor", {}], ["local_files_roots", { request: { view: {} } }],
    ["local_files_roots", { view: {}, actor: {} }], ["local_files_read_preview", { view: {}, entryRef: "ref", expectedRevision: "r", maxBytes: 99999 }]])
    await assert.rejects(invokeOwnerLocalFiles(context, command, args));
  assert.equal(calls, 0);
});

test("raw file timeout retains only late metadata, blocks new reads/writes and never retries", async () => {
  let done, calls = 0;
  const context = { report: {}, persist: async () => {}, peer: { page: { evaluate: () => { calls++; return new Promise((resolve) => { done = resolve; }); } } } };
  await assert.rejects(invokeOwnerLocalFiles(context, "local_files_view_open", { windowKey: "inert-unit-window" }, { timeoutMs: 5 }), /outcome_unknown_no_replay/);
  assert.equal(context.unknown, true); assert.equal(context.report.status, "HOLD");
  done({ result: { private_untrusted_body: "must-not-be-journaled" } }); await new Promise((resolve) => setImmediate(resolve));
  assert.equal(context.report.owner_local_files_commands[0].late_result.status, "result_observed_requires_binding_review");
  assert.equal(JSON.stringify(context.report).includes("must-not-be-journaled"), false);
  await assert.rejects(invokeOwnerLocalFiles(context, "local_files_roots", { view: {} }), /call_not_safe/);
  assert.equal(calls, 1);
});

test("stage dispatch remains manual and accepts no caller path or actor override", async () => {
  assert.ok(description().stages.includes("local-files-owner")); assert.equal(description().paid_operations_automatic_on_start, 0);
  await assert.rejects(runStage({}, { stage: "local-files-owner", path: "I:/private", actor: "owner" }), /stdin_command_fields_invalid/);
});
