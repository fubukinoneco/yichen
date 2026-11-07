import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { lstat, mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { tmpdir } from "node:os";
import test from "node:test";
import { loadEducationSavedFileModels, runEducationSavedFileReadback } from "./education-saved-file-readback.mjs";

const clone = (value) => structuredClone(value);
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");

async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), "yichen-education-file-"));
  t.after(async () => {
    const actual = await realpath(root);
    assert.equal(dirname(actual).toLowerCase(), (await realpath(tmpdir())).toLowerCase());
    assert.ok(basename(actual).startsWith("yichen-education-file-") && !(await lstat(root)).isSymbolicLink());
    await rm(actual, { recursive: true, force: true });
  });
  const installation = join(root, "installation"), data = join(root, "data");
  await mkdir(installation); await mkdir(data);
  const owner = { person_id: "a".repeat(64), device_id: "b".repeat(32), workspace_id: "c".repeat(32) };
  const state = { calls: [], instances: [], runtime: new Map(), files: new Map(), savedPaths: [],
    authOverride: {}, rootMismatch: false, freshFault: null, saveFault: null, contaminateTarget: false, conflict: false,
    initialRevisionOverride: null };
  const entry = (id) => {
    const current = state.runtime.get(id);
    return { instance: { contract_version: 1, owner_kind: "component", owner_id: "yichen.research_reader", instance_id: id,
      person_id: owner.person_id, workspace_id: owner.workspace_id, lifecycle: "active", revision: current.revision }, status: clone(current.status) };
  };
  const key = (payload) => `${payload.instance_id}|${payload.relative_path}`;
  const context = { identity: clone(owner), paths: { installation, data }, call: async (name, command, payload) => {
    state.calls.push({ name, command, payload: clone(payload) });
    switch (command) {
      case "identity.auth_status": return { phase: "authenticated", session_kind: "formal_device", person_id: owner.person_id,
        device_id: owner.device_id, personal_workspace_id: owner.workspace_id, ...state.authOverride };
      case "desktop.version_maintenance": return { installation_root: state.rootMismatch ? root : installation, data_root: data };
      case "component.instance_list": return { instances: clone(state.instances) };
      case "component.catalog": return { catalog: { generation: 1, catalog_hash: "d".repeat(64) }, components: [{ component_id: "yichen.research_reader", enabled: true }] };
      case "component.instance_create": {
        const instance = { instance_id: `headless-reader-${state.instances.length + 1}`, component_id: payload.component_id,
          component_version: "0.0.0", state: "active", revision: 1, person_id: owner.person_id, workspace_id: owner.workspace_id };
        state.instances.push(instance);
        const contaminated = state.freshFault === "status" || state.contaminateTarget && state.instances.length === 2;
        state.runtime.set(instance.instance_id, { revision: state.initialRevisionOverride ?? instance.revision + (contaminated ? 1 : 0),
          status: contaminated ? { dirty: false } : null });
        return { status: state.freshFault === "existing" ? "existing" : "created", instance: clone(instance) };
      }
      case "component.instance_status_get": return entry(payload.instance_id);
      case "component.instance_status_publish": {
        const current = state.runtime.get(payload.instance_id);
        assert.equal(payload.expected_runtime_revision, current.revision);
        if (state.conflict) {
          current.revision++; state.conflict = false;
          throw Object.assign(new Error("Observed another runtime writer"), { code: "component.instance_status_revision_conflict" });
        }
        current.revision++; current.status = clone(payload.status); return entry(payload.instance_id);
      }
      case "component.content_get": return { snapshot: state.freshFault === "content" ? {} : null, pending_patches: [] };
      case "component.user_data.read": return { bytes: state.freshFault === "store" ? [1, 2, 3] : clone(state.files.get(key(payload)) ?? null) };
      case "component.user_data.list": {
        const prefix = key(payload) + "/";
        return { entries: [...state.files].filter(([path]) => path.startsWith(prefix) && !path.slice(prefix.length).includes("/"))
          .map(([path, bytes]) => ({ name: path.slice(prefix.length), kind: "file", size_bytes: bytes.length })) };
      }
      case "component.user_data.atomic_replace": state.files.set(key(payload), clone(payload.bytes)); return { applied: true };
      case "component.user_data.delete": state.files.delete(key(payload)); return { applied: true };
      case "system_file_picker.save_resource_file": {
        assert.deepEqual(payload.component_scope, { component_id: "yichen.research_reader", instance_id: state.instances[0].instance_id });
        assert.equal(payload.file.suggested_name, "reading-session.json"); assert.equal(payload.file.format, "json");
        assert.equal(payload.file.mime_type, "application/json");
        const bytes = Buffer.from(payload.file.bytes), digest = sha(bytes);
        const relative_path = `resource-data/${owner.person_id}/yichen.research_reader/${digest}/reading-session.json`;
        const path = join(installation, ...relative_path.split("/"));
        await mkdir(dirname(path), { recursive: true });
        await writeFile(path, state.saveFault === "disk_body" ? "{}" : bytes, { flag: "wx" });
        state.savedPaths.push(path);
        if (state.saveFault === "unknown") {
          state.unknownError = Object.assign(new Error("Original resource-save transport Unknown"), { code: "file_picker.resource_save_effect_uncertain" });
          throw state.unknownError;
        }
        const result = { file: { status: "saved", display_name: "reading-session.json", size_bytes: bytes.length, failure: null,
          message_key: "system_file_picker.resource_file.saved" }, relative_path, sha256: digest };
        if (state.saveFault === "bad_path") result.relative_path = "../unrelated.json";
        if (state.saveFault === "bad_hash") result.sha256 = "f".repeat(64);
        if (state.saveFault === "bad_size") result.file.size_bytes++;
        if (state.saveFault === "cancelled") result.file.status = "cancelled";
        return result;
      }
      default: throw new Error(`Unexpected native command ${command}`);
    }
  } };
  return { root, owner, context, state };
}

const resourceCalls = (state) => state.calls.filter((call) => call.command === "system_file_picker.save_resource_file");
const writes = (state) => state.calls.filter((call) => /instance_create|publish|atomic_replace|delete|save_resource_file/u.test(call.command));

test("education native adapter saves the original controller export, reads real bytes, then imports into another empty owner", async (t) => {
  const f = await fixture(t);
  const evidence = await runEducationSavedFileReadback(f.context);
  const models = await loadEducationSavedFileModels();
  assert.equal(evidence.status, "passed");
  assert.equal(evidence.created_instances.length, 2);
  assert.notEqual(evidence.source_instance_id, evidence.target_instance_id);
  assert.equal(evidence.source_disposed_before_target_creation, true);
  assert.equal(evidence.controllers_disposed, true);
  assert.equal(evidence.imported_matches_file, true);
  assert.equal(evidence.target_task_entries, 0);
  assert.equal(evidence.model_requests, 0);
  assert.equal(evidence.picker_selection_performed, false);
  assert.equal(evidence.instance_initialization.length, 2);
  for (const initialized of evidence.instance_initialization) {
    assert.equal(initialized.created.status, "created");
    assert.equal(initialized.created.instance.revision, 1);
    assert.equal(initialized.initial_status.status, null);
    assert.equal(initialized.initial_status.instance.revision, initialized.created.instance.revision);
    assert.equal(initialized.accepted_initial_revision, initialized.created.instance.revision);
    const firstPublish = f.state.calls.find((call) => call.command === "component.instance_status_publish"
      && call.payload.instance_id === initialized.created.instance.instance_id);
    assert.equal(firstPublish.payload.expected_runtime_revision, initialized.created.instance.revision);
  }
  assert.equal(resourceCalls(f.state).length, 1);
  const bytes = await readFile(f.state.savedPaths[0]);
  assert.equal(sha(bytes), evidence.native_save_receipt.sha256);
  assert.equal(bytes.length, evidence.native_save_receipt.file.size_bytes);
  assert.deepEqual(models.parseReadingFile(bytes.toString("utf8")), evidence.saved_reading);
  assert.equal(evidence.saved_reading.session.bookmarks.length, 1);
  assert.equal(evidence.saved_reading.session.settings.fontSize, 20);
  assert.equal(evidence.saved_reading.page, "visual_novel");
  assert.deepEqual(Object.keys(JSON.parse(bytes)).sort(), ["format", "package", "page", "session"]);
  assert.ok(!bytes.toString("utf8").includes("Instance-only draft"));
  assert.ok(!f.state.calls.some((call) => /select|register|activate|workbench|task_submit|resource\.manager/u.test(call.command)));
});

test("education native adapter rejects changed authenticated owner or native installation before creating anything", async (t) => {
  for (const fault of ["locked", "person", "workspace", "root"]) {
    const f = await fixture(t);
    if (fault === "locked") f.state.authOverride.phase = "locked";
    if (fault === "person") f.state.authOverride.person_id = "f".repeat(64);
    if (fault === "workspace") f.state.authOverride.personal_workspace_id = "f".repeat(32);
    if (fault === "root") f.state.rootMismatch = true;
    const evidence = {};
    await assert.rejects(runEducationSavedFileReadback(f.context, evidence), /authenticated_owner_mismatch|native_roots_mismatch/);
    assert.equal(evidence.status, "held_no_replay");
    assert.equal(writes(f.state).length, 0);
  }
});

test("education native adapter refuses reused or already populated source instances instead of attaching a second writer", async (t) => {
  for (const fault of ["existing", "status", "content", "store"]) {
    const f = await fixture(t);
    f.state.freshFault = fault;
    await assert.rejects(runEducationSavedFileReadback(f.context));
    assert.equal(f.state.calls.filter((call) => call.command === "component.instance_create").length, 1);
    assert.equal(f.state.calls.filter((call) => /publish|atomic_replace|delete|save_resource_file/u.test(call.command)).length, 0);
  }
});

test("education initial status is captured before rejection and must match the original created revision, not zero or a later revision", async (t) => {
  for (const revision of [0, 2]) {
    const f = await fixture(t);
    f.state.initialRevisionOverride = revision;
    const evidence = {};
    await assert.rejects(runEducationSavedFileReadback(f.context, evidence), /instance_creation_status_mismatch/);
    assert.equal(evidence.status, "held_no_replay");
    assert.equal(evidence.instance_initialization.length, 1);
    const initialized = evidence.instance_initialization[0];
    assert.equal(initialized.created.instance.revision, 1);
    assert.equal(initialized.initial_status.instance.revision, revision);
    assert.equal(initialized.initial_status.status, null);
    assert.equal(Object.hasOwn(initialized, "accepted_initial_revision"), false);
    assert.equal(f.state.calls.at(-1).command, "component.instance_status_get");
    assert.equal(f.state.calls.filter((call) => /publish|atomic_replace|delete|save_resource_file/u.test(call.command)).length, 0);
  }
});

test("education saved-file receipt and disk body must agree before any target instance is created", async (t) => {
  for (const fault of ["bad_path", "bad_hash", "bad_size", "cancelled", "disk_body"]) {
    const f = await fixture(t);
    f.state.saveFault = fault;
    const evidence = {};
    await assert.rejects(runEducationSavedFileReadback(f.context, evidence));
    assert.equal(evidence.status, "held_no_replay");
    assert.equal(resourceCalls(f.state).length, 1);
    assert.equal(f.state.instances.length, 1);
    assert.equal(f.state.calls.at(-1).command, "system_file_picker.save_resource_file");
  }
});

test("education native save Unknown preserves the original error and committed file without replay, flush or target creation", async (t) => {
  const f = await fixture(t);
  f.state.saveFault = "unknown";
  const evidence = {};
  await assert.rejects(runEducationSavedFileReadback(f.context, evidence), (error) => error === f.state.unknownError);
  assert.equal(evidence.status, "held_no_replay");
  assert.equal(resourceCalls(f.state).length, 1);
  assert.equal(f.state.instances.length, 1);
  assert.equal(f.state.calls.at(-1).command, "system_file_picker.save_resource_file");
  assert.ok((await readFile(f.state.savedPaths[0])).length > 0);
  const before = f.state.calls.length;
  await assert.rejects(runEducationSavedFileReadback(f.context), /attempt_already_used_no_replay/);
  assert.equal(f.state.calls.length, before);
});

test("education target must be separately fresh and unwritten even after source export succeeds", async (t) => {
  const f = await fixture(t);
  f.state.contaminateTarget = true;
  const evidence = {};
  await assert.rejects(runEducationSavedFileReadback(f.context, evidence), /instance_already_has_writer/);
  assert.equal(evidence.file.independent_disk_readback, true);
  assert.equal(evidence.source_disposed_before_target_creation, true);
  assert.equal(f.state.instances.length, 2);
  assert.equal(resourceCalls(f.state).length, 1);
  assert.ok(!f.state.calls.some((call) => call.payload.instance_id === evidence.created_instances[1]
    && /publish|atomic_replace|delete/u.test(call.command)));
});

test("education controller cannot adopt a concurrent runtime writer revision and republish over it", async (t) => {
  const f = await fixture(t);
  f.state.conflict = true;
  await assert.rejects(runEducationSavedFileReadback(f.context), /instance_writer_changed/);
  assert.equal(f.state.calls.filter((call) => call.command === "component.instance_status_publish").length, 1);
  assert.equal(resourceCalls(f.state).length, 0);
});
