import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readFile } from "node:fs/promises";
import { isAbsolute, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { pathKey } from "./native-session.mjs";

// Acceptance adapter only. Its caller owns the authenticated App and normal exit.
const COMPONENT = "yichen.research_reader";
const attempted = new WeakSet();
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const need = (condition, code) => { if (!condition) throw new Error(`education_saved_file.${code}`); };
let modelsPromise;

export function loadEducationSavedFileModels() {
  modelsPromise ??= (async () => {
    const { build } = await import("esbuild");
    const root = fileURLToPath(new URL("../../", import.meta.url));
    const base = join(root, ".validation");
    await mkdir(base, { recursive: true });
    const directory = await mkdtemp(join(base, "education-saved-file-models-"));
    const outfile = join(directory, "models.mjs");
    // Like the existing research-reader test runner, retain normal package resolution.
    await build({ absWorkingDir: root, stdin: { resolveDir: root, sourcefile: "education-saved-file-models.mjs", contents: `
export { ResearchReaderController, parseReadingFile, serializeReadingFile, serializeReaderState } from "./components/system/yichen.research_reader/frontend/controller.ts";
export { saveReadingPackage } from "./components/system/yichen.research_reader/frontend/host-ports.ts";
export { createUserDataDocumentStore } from "./apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts";
export { createComponentAuthorRuntimePortCore } from "./apps/yichen-desktop-ui/src/components/component-author-runtime-core.ts";
` }, outfile, bundle: true, platform: "node", format: "esm", packages: "external", logLevel: "silent" });
    return import(pathToFileURL(outfile).href);
  })();
  return modelsPromise;
}

async function authenticatedScope(context) {
  need(typeof context?.call === "function" && typeof context.identity === "object"
    && [context.paths?.installation, context.paths?.data].every((value) => typeof value === "string" && isAbsolute(value)), "explicit_native_scope_required");
  const owner = await context.call("identity_auth_status", "identity.auth_status", {});
  need(owner.phase === "authenticated" && owner.session_kind === "formal_device"
    && owner.person_id === context.identity.person_id && owner.device_id === context.identity.device_id
    && owner.personal_workspace_id === context.identity.workspace_id
    && /^[a-f0-9]{64}$/u.test(owner.person_id ?? "") && /^[a-f0-9]{32}$/u.test(owner.personal_workspace_id ?? ""), "authenticated_owner_mismatch");
  const version = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
  need(typeof version.installation_root === "string" && typeof version.data_root === "string"
    && pathKey(version.installation_root) === pathKey(context.paths.installation)
    && pathKey(version.data_root) === pathKey(context.paths.data), "native_roots_mismatch");
  return { person_id: owner.person_id, device_id: owner.device_id, workspace_id: owner.personal_workspace_id };
}

function nativeDocumentStore(context, instanceId, models) {
  const root = `instances/i-${hash(instanceId)}/reading-session-v1`;
  const payload = (path) => ({ contract_version: 1, component_id: COMPONENT, instance_id: instanceId, relative_path: `${root}/${path}` });
  return models.createUserDataDocumentStore({
    read: async (path) => {
      const result = await context.call("component_user_data_read", "component.user_data.read", payload(path));
      return result.bytes === null ? null : Uint8Array.from(result.bytes);
    },
    list: async (path) => (await context.call("component_user_data_list", "component.user_data.list", payload(path))).entries,
    atomicReplace: async (path, bytes) => {
      const result = await context.call("component_user_data_atomic_replace", "component.user_data.atomic_replace", { ...payload(path), bytes });
      need(result.applied === true, "working_state_write_not_confirmed");
    },
    delete: async (path) => { await context.call("component_user_data_delete", "component.user_data.delete", payload(path)); },
  });
}

async function freshReader(context, owner, models, hostFiles, evidence) {
  const listed = await context.call("component_instance_list", "component.instance_list", {});
  const catalog = await context.call("component_catalog", "component.catalog", {});
  need(catalog.components.some((item) => item.component_id === COMPONENT && item.enabled), "component_unavailable");
  const created = await context.call("component_instance_create", "component.instance_create", { catalog: catalog.catalog, component_id: COMPONENT });
  const initialization = { created: { status: created.status, instance: structuredClone(created.instance ?? null) } };
  evidence.instance_initialization.push(initialization);
  const instance = created.instance;
  need(created.status === "created" && instance?.component_id === COMPONENT && instance.state === "active"
    && instance.person_id === owner.person_id && instance.workspace_id === owner.workspace_id
    && Number.isSafeInteger(instance.revision) && instance.revision >= 1
    && !listed.instances.some((item) => item.instance_id === instance.instance_id), "fresh_native_instance_required");
  evidence.created_instances.push(instance.instance_id);
  const statusPayload = { instance_id: instance.instance_id };
  const initial = await context.call("component_instance_status_get", "component.instance_status_get", statusPayload);
  initialization.initial_status = structuredClone(initial);
  need(initial.status === null, "instance_already_has_writer");
  need(initial.instance.owner_kind === "component" && initial.instance.owner_id === COMPONENT
    && initial.instance.instance_id === instance.instance_id && initial.instance.person_id === owner.person_id
    && initial.instance.workspace_id === owner.workspace_id && initial.instance.lifecycle === "active"
    && initial.instance.revision === instance.revision, "instance_creation_status_mismatch");
  initialization.accepted_initial_revision = instance.revision;
  const contentPayload = { contract_version: 1, instance_id: instance.instance_id };
  const initialContent = await context.call("component_content_get", "component.content_get", contentPayload);
  need(initialContent.snapshot === null && initialContent.pending_patches.length === 0, "instance_has_existing_content");
  const store = nativeDocumentStore(context, instance.instance_id, models);
  const empty = await store.load();
  need(empty.bytes === null && empty.revision === 0 && !empty.recovered, "instance_has_existing_working_state");
  let expectedStatusRevision = instance.revision;
  const diagnostics = [];
  const unavailable = async () => { throw new Error("education_saved_file.operation_out_of_scope"); };
  const observe = async (input) => { diagnostics.push(input); };
  const runtime = models.createComponentAuthorRuntimePortCore(COMPONENT, instance.instance_id, {
    backend: {
      status: async () => {
        const current = await context.call("component_instance_status_get", "component.instance_status_get", statusPayload);
        need(current.instance.person_id === owner.person_id && current.instance.workspace_id === owner.workspace_id
          && current.instance.lifecycle === "active" && current.instance.revision === expectedStatusRevision, "instance_writer_changed");
        return current;
      },
      publishStatus: async (_instance, expected_runtime_revision, status) => {
        need(expected_runtime_revision === expectedStatusRevision, "instance_writer_changed");
        const result = await context.call("component_instance_status_publish", "component.instance_status_publish", { ...statusPayload, expected_runtime_revision, status });
        need(result.instance.revision === expectedStatusRevision + 1, "status_write_not_confirmed");
        expectedStatusRevision = result.instance.revision;
        return result;
      },
      content: () => context.call("component_content_get", "component.content_get", contentPayload),
      publishContent: unavailable, rejectContentPatch: unavailable, pullCommands: unavailable, acknowledgeCommand: unavailable,
      subscribeCommands: unavailable, subscribeContentPatches: unavailable, writeFile: unavailable,
    },
    services: { registerProjectionHandoff: () => () => {}, acquireInstanceResource: unavailable, acquireInstanceService: unavailable },
    diagnostics: { diagnosticTraceId: () => undefined, notifyYichenDiagnostic: (input) => { diagnostics.push(input); },
      recordYichenDiagnostic: observe, recordYichenDiagnosticWithoutNotification: observe },
  });
  // No projection or timer-driven playback is mounted. Explicit controller operations drain its original writer.
  let timerId = 0;
  const timers = new Set();
  const controller = new models.ResearchReaderController(runtime, { store, requestId: randomUUID,
    schedule: () => { const id = ++timerId; timers.add(id); return id; }, cancel: (id) => timers.delete(id),
    workbench: { taskSubmit: unavailable, taskGet: unavailable, taskList: unavailable, taskCancel: unavailable,
      terminalReportPull: unavailable, terminalReportAck: unavailable }, prepareSource: unavailable,
    openPackage: hostFiles.openPackage, savePackage: hostFiles.savePackage,
  });
  const reader = { controller, store, diagnostics, timers, instance_id: instance.instance_id };
  hostFiles.readers.push(reader);
  await controller.initialize();
  const state = controller.getSnapshot();
  need(!state.loaded && state.questionDraft === "" && state.preparedSource === null
    && state.taskOwner.ownerInstanceId === instance.instance_id && state.taskOwner.entries.length === 0
    && state.taskOwner.history === null, "controller_not_initially_empty");
  return reader;
}

/** Existing native session only; never starts, logs in, activates a view, or opens a picker. */
export async function runEducationSavedFileReadback(context, evidence = {}) {
  need(context && typeof context === "object" && !attempted.has(context), "attempt_already_used_no_replay");
  need(Object.keys(evidence).length === 0, "fresh_evidence_required");
  attempted.add(context);
  Object.assign(evidence, { schema_version: 1, kind: "education_saved_file_native_readback", status: "running", phase: "preflight",
    created_instances: [], instance_initialization: [], model_requests: 0, picker_selection_performed: false,
    limits: ["Controller/parser import of bytes independently read from the exact native saved-file receipt; not a system-picker authorization test.",
      "Fresh native metadata/runtime and empty status/content/store guard one headless writer; no live public projection-count or writer-lease interface exists.",
      "No view activation; the caller must not concurrently open these fresh instance IDs. No rendered UI, real model or installed-upgrade claim."] });
  const readers = [];
  let saved = null, exportError = null;
  try {
    const models = await loadEducationSavedFileModels();
    const owner = await authenticatedScope(context);
    evidence.owner = owner;
    const hostFiles = { readers, openPackage: async () => { throw new Error("education_saved_file.import_not_bound"); },
      savePackage: async (text) => {
        need(saved === null && exportError === null, "save_already_attempted_no_replay");
        try {
          const result = await models.saveReadingPackage({ saveResourceFile: async (file) => {
            const component_scope = { component_id: COMPONENT, instance_id: evidence.source_instance_id };
            const receipt = await context.call("system_file_picker_save_resource_file", "system_file_picker.save_resource_file", { component_scope, file });
            evidence.native_save_receipt = receipt;
            saved = { text, bytes: Buffer.from(file.bytes), receipt };
            return receipt;
          } }, text);
          need(result !== null, "save_cancelled");
          return result;
        } catch (error) { exportError = error; readers.forEach((reader) => reader.controller.pauseProjection()); throw error; }
      } };
    evidence.phase = "source_instance";
    const source = await freshReader(context, owner, models, hostFiles, evidence);
    evidence.source_instance_id = source.instance_id;
    await source.controller.useDemo("textbook");
    source.controller.navigate("visual_novel");
    source.controller.act({ type: "advance" });
    source.controller.act({ type: "settings", patch: { fontSize: 20 } });
    source.controller.act({ type: "bookmark", label: "Independent saved-file readback" });
    source.controller.setQuestionDraft("Instance-only draft must not enter the saved file");
    await source.controller.retrySave();
    const original = source.controller.getSnapshot();
    const expectedText = models.serializeReadingFile(original);
    evidence.phase = "native_resource_save";
    await source.controller.exportPackage();
    if (exportError) throw exportError;
    need(saved !== null && source.controller.getSnapshot().error === null, "export_not_confirmed");
    const expectedSha = hash(saved.bytes);
    const expectedPath = `resource-data/${owner.person_id}/${COMPONENT}/${expectedSha}/reading-session.json`;
    const receipt = saved.receipt;
    need(saved.text === expectedText && receipt.file.status === "saved" && receipt.file.size_bytes === saved.bytes.length
      && receipt.sha256 === expectedSha && receipt.relative_path === expectedPath
      && source.controller.getSnapshot().lastExportPath === expectedPath, "save_receipt_mismatch");
    evidence.phase = "independent_disk_readback";
    const bytes = await readFile(join(context.paths.installation, ...expectedPath.split("/")));
    assert.deepEqual(bytes, saved.bytes);
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    const reading = models.parseReadingFile(text);
    assert.equal(text, expectedText);
    assert.deepEqual(Object.keys(JSON.parse(text)).sort(), ["format", "package", "page", "session"]);
    assert.deepEqual(reading, { package: original.package, session: original.session, page: original.page });
    need(reading.session.bookmarks.length === 1 && reading.session.settings.fontSize === 20, "nonempty_progress_required");
    evidence.file = { relative_path: expectedPath, sha256: hash(bytes), size_bytes: bytes.length, independent_disk_readback: true };
    await source.controller.dispose();
    evidence.source_disposed_before_target_creation = true;
    evidence.phase = "empty_target_import";
    hostFiles.openPackage = async () => text;
    const target = await freshReader(context, owner, models, hostFiles, evidence);
    evidence.target_instance_id = target.instance_id;
    need(target.instance_id !== source.instance_id, "distinct_target_required");
    await target.controller.importPackage();
    const imported = target.controller.getSnapshot();
    need(imported.loaded && imported.error === null && imported.questionDraft === "" && imported.questions.length === 0
      && imported.preparedSource === null && imported.taskOwner.ownerInstanceId === target.instance_id
      && imported.taskOwner.entries.length === 0 && imported.taskOwner.history === null, "independent_import_not_confirmed");
    assert.equal(models.serializeReadingFile(imported), text);
    const persisted = await target.store.load();
    need(persisted.bytes !== null && !persisted.recovered && persisted.revision > 0, "import_working_state_not_confirmed");
    assert.deepEqual(persisted.bytes, models.serializeReaderState(imported));
    await target.controller.dispose();
    need(readers.every((reader) => reader.diagnostics.length === 0 && reader.timers.size === 0), "controller_diagnostic_or_timer_remaining");
    Object.assign(evidence, { phase: "completed", status: "passed", saved_reading: reading, imported_matches_file: true,
      target_task_entries: 0, target_working_revision: persisted.revision, controllers_disposed: true });
    return evidence;
  } catch (error) {
    readers.forEach((reader) => reader.controller.pauseProjection());
    evidence.status = "held_no_replay";
    evidence.failure = /^education_saved_file\.[a-z_]+$/u.test(error?.message ?? "") ? error.message : "education_saved_file.native_or_contract_failure";
    // Do not dispose/flush or save again after an uncertain operation. The caller retains its native journal.
    throw error;
  }
}
