import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { appendFile, lstat, mkdir, mkdtemp, open, readFile, readdir, realpath, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { pathKey as nativePathKey, systemPowerShell } from "./native-session.mjs";
import { observeInstalledSharedSovitsWorker, readInstalledSharedSovitsBinding, SHARED_SOVITS_MODES,
  validateSharedSovitsEffective, validateSharedSovitsWorker } from "./installed-shared-sovits-binding.mjs";

// Installed-product hooks only. The release runner owns identity, App and update lifecycle.
export const EVIDENCE_CLASS = "SYNTHETIC_MODEL_REAL_INSTALLED_OWNER_CONTINUITY";
export const MODEL = "synthetic-internal-owner-continuity";
export const INSTALLED_CPU_SPEECH_ENV = "YICHEN_VERIFY_INSTALLED_CPU_SPEECH";
export const VOICE_TEST_CONFIG_ENV = "YICHEN_VOICE_TEST_CONFIG";
const CPU_SPEECH_CHANNEL = "gpt_sovits_minimal";
const CPU_SPEECH_TEXTS = ["\u4f60\u597d\u3002", "\u4eca\u5929\u5f88\u597d\u3002"];
const CPU_SPEECH_MAX_AUDIO_BYTES = 16 * 1024 * 1024;
const CPU_SPEECH_PYTHON = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal/python-runtime/python.exe";
const runProcessFile = promisify(execFile);
const CPU_WORKER_PID_OBSERVER = `$ErrorActionPreference = 'Stop'
$value = $env:YICHEN_VERIFY_CPU_WORKER_PID
if ($value -cnotmatch '^[1-9][0-9]*$') { throw 'test.cpu_worker_pid_invalid' }
$targetId = [int]::Parse($value, [Globalization.CultureInfo]::InvariantCulture)
$target = Get-Process -Id $targetId -ErrorAction Stop
[pscustomobject]@{ pid = [int]$target.Id; executable = [string]$target.Path
  creation_ticks_utc = $target.StartTime.ToUniversalTime().Ticks.ToString([Globalization.CultureInfo]::InvariantCulture)
} | ConvertTo-Json -Compress
`;
const MAX_BODY = 8 * 1024 * 1024;
const MAX_REPLY = 4 * 1024 * 1024;
// Declared local-provider codes are diagnostics, never permission to retry.
const SOVITS_HTTP_ERROR_CODES = new Set(["SOVITS-OPERATION", "SOVITS-INPUT", "SOVITS-BUSY", "SOVITS-CONFIG",
  "SOVITS-RUNTIME-MISSING", "SOVITS-CANCELLED", "SOVITS-RUNTIME-INCOMPLETE", "SOVITS-INFERENCE", "SOVITS-TIMEOUT"]);
const FIELD = "temporary_memo";
const instances = new Map();
const nativeSeeds = new Map();
const managedNotebookContexts = new WeakMap();
const ownedProviderResources = new WeakMap();
const SETTINGS_CHANNEL_FIELDS = ["channel_id", "provider_id", "adapter", "channel_role", "system_managed", "enabled",
  "native_web_search_enabled", "base_url", "auth_kind", "api_key_configured", "api_key_present", "credential_ref",
  "credential_ref_present", "max_concurrent", "headers", "models", "options"];
const SETTINGS_TABLES = Object.freeze([
  ["formal_memory", true], ["event_records", true], ["cognition_records", true], ["temporary_knowledge", true],
  ["relationship_records", true], ["social_organizations", true], ["weekly_journals", true], ["monthly_journals", true],
  ["yearly_journals", true], ["relationship_person_edges", false], ["relationship_account_bindings", false],
  ["social_organization_memberships", false], ["restore_row_errors", false],
]);
const SETTINGS_PAGE_SIZE = 5;
const SETTINGS_MAX_PAGES = 32;
const SETTINGS_MAX_DETAIL_BYTES = 256 * 1024;
const SETTINGS_MAX_BYTES = 8 * 1024 * 1024;
let businessModels;
const clone = (value) => structuredClone(value);
const digest = (value) => createHash("sha256").update(typeof value === "string" || Buffer.isBuffer(value)
  ? value : JSON.stringify(value)).digest("hex");
const requireFact = (condition, code) => { if (!condition) throw new Error(`owner_readback.${code}`); };
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const safeError = (error) => /^owner_readback\.[a-z_]+$/.test(error?.message ?? "")
  ? error.message : "owner_readback.contract_assertion_or_native_failure";

export function assertFormalMemoryPreserved(before, after) {
  requireFact(before && after && typeof before === "object" && typeof after === "object"
    && !Array.isArray(before) && !Array.isArray(after), "formal_memory_projection_invalid");
  const field = "mutation_capabilities";
  const added = !Object.hasOwn(before, field) && Object.hasOwn(after, field);
  const readOnly = { allowed_actions: [], denied_actions: {}, schema_version: 1 };
  for (const record of [before, after]) {
    if (Object.hasOwn(record, field)) requireFact(isDeepStrictEqual(record[field], readOnly),
      "formal_memory_read_only_capabilities_changed");
  }
  // New permission metadata is not stored memory content. Only this exact addition is allowed.
  const compared = { ...after };
  if (added) delete compared[field];
  requireFact(isDeepStrictEqual(before, compared), "formal_memory_projection_changed");
  return { read_only_capabilities_added: added };
}

export async function loadNativeOwnerModels() {
  businessModels ??= (async () => {
    const { build } = await import("esbuild");
    const root = fileURLToPath(new URL("../../", import.meta.url));
    const paths = {
      notebook: "apps/yichen-desktop-ui/src/tools/document-core/document-model.ts",
      officeRecord: "apps/yichen-desktop-ui/src/modules/notebook/office-record.ts",
      officeNative: "apps/yichen-desktop-ui/src/tools/office/host/native-codec.ts",
      workbook: "apps/yichen-desktop-ui/src/tools/office/workbook/model.ts",
      deck: "apps/yichen-desktop-ui/src/tools/office/slides/controller.ts",
      reader: "components/system/yichen.research_reader/frontend/controller.ts",
      document: "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts",
      author: "apps/yichen-desktop-ui/src/components/component-author-runtime-core.ts",
    };
    const base = join(root, ".validation");
    await mkdir(base, { recursive: true });
    const directory = await mkdtemp(join(base, "native-owner-models-"));
    // Retain normal package resolution and the real raster codec aliases.
    const dependencyRequire = createRequire(import.meta.url);
    const alias = Object.fromEntries(["jpg", "png", "webp"].map((kind) => {
      const specifier = `image-size/dist/types/${kind}.js`;
      return [specifier, dependencyRequire.resolve(specifier)];
    }));
    const result = {};
    for (const [key, path] of Object.entries(paths)) {
      const outfile = join(directory, `${key}.mjs`);
      await build({ absWorkingDir: root, entryPoints: [path], bundle: true, outfile,
        platform: "node", format: "esm", packages: "external", alias, loader: { ".css": "text" }, logLevel: "silent" });
      result[key] = await import(pathToFileURL(outfile).href);
    }
    return result;
  })();
  return businessModels;
}

export async function nativeOwnerScope(context) {
  contextKey(context);
  requireFact(typeof context.native?.findOwnedProcess === "function", "native_owned_process_observer_required");
  const auth = await context.call("identity_auth_status", "identity.auth_status", {});
  requireFact(auth.phase === "authenticated" && auth.session_kind === "formal_device"
    && auth.person_id === context.identity.person_id && auth.device_id === context.identity.device_id
    && /^[a-f0-9]{32}$/.test(auth.personal_workspace_id ?? ""), "native_owner_identity_mismatch");
  const version = await context.call("desktop_version_maintenance", "desktop.version_maintenance", { operation: "status" });
  requireFact(typeof version.program_root === "string" && typeof version.data_root === "string" && typeof version.installation_root === "string"
    && nativePathKey(version.data_root) === nativePathKey(context.paths.data)
    && nativePathKey(version.installation_root) === nativePathKey(context.paths.installation), "native_owner_root_mismatch");
  const process = await context.native.findOwnedProcess(join(version.program_root, "yichen.exe"));
  requireFact(Number.isSafeInteger(process.pid) && process.pid > 0 && /^[0-9]+$/.test(process.creation_ticks_utc ?? "")
    && nativePathKey(process.executable) === nativePathKey(join(version.program_root, "yichen.exe")), "native_owner_process_unknown");
  return { person_id: auth.person_id, device_id: auth.device_id, workspace_id: auth.personal_workspace_id,
    process, build_id: version.release?.build_id ?? null };
}

const notebookCall = (context, command, payload) => context.call("notebook_native_command", command, payload);
async function ownerMutation(context, name, command, payload) {
  const intent = clone(payload);
  if (intent.scope_token) {
    intent.scope_token = { owner_person_id: intent.scope_token.owner_person_id, workspace_id: intent.scope_token.workspace_id };
  }
  if (Array.isArray(intent.bytes)) {
    intent.body_sha256 = digest(Buffer.from(intent.bytes));
    intent.body_byte_length = intent.bytes.length;
    delete intent.bytes;
  }
  // Intent is not a receipt. It survives an unknown IPC so the original owner
  // operation/revision/path can be queried without creating a second mutation.
  await appendFile(join(context.paths.root, "native-persistent-owner-intents.jsonl"), JSON.stringify({
    kind: "native_owner_intent_not_acknowledgement", command, intent, observed_at_utc: new Date().toISOString(),
  }) + "\n");
  context.ownerMutationRejection = null;
  const journal = context.report?.commands;
  const before = Array.isArray(journal) ? journal.length : -1;
  try { return await context.call(name, command, payload); }
  catch (error) {
    const row = before >= 0 && context.report?.commands === journal && journal.length === before + 1 ? journal[before] : null;
    if (error?.semantic === true && error.commandBindingValid === false && row?.command === command
      && row.outcome === "rejected" && row.stage === "submitted" && typeof row.code === "string"
      && /^[a-z][a-z0-9_.]{0,119}$/.test(row.code)
      && !Object.hasOwn(row, "late_result") && row.timed_out !== true && row.timeout !== true) {
      // Only the correlated journal code is safe to retain; exception messages can contain configuration.
      context.ownerMutationRejection = { command, code: row.code, outcome: row.outcome, stage: row.stage,
        semantic: true, command_binding_valid: false };
    }
    throw error;
  }
}
async function notebookScope(context, owner) {
  const inspected = await notebookCall(context, "notebook.inspect", {});
  requireFact(inspected.store_version === 2 && inspected.scope_token.owner_person_id === owner.person_id
    && inspected.scope_token.workspace_id === owner.workspace_id && typeof inspected.scope_token.auth_epoch === "string",
  "new_notebook_scope_mismatch");
  return inspected.scope_token;
}

function officeDocuments(marker, models) {
  const workbook = models.workbook.createWorkbookDocument({ id: `owner-workbook-${randomBytes(12).toString("hex")}`,
    title: `${marker} workbook` });
  workbook.model.sheets[workbook.model.sheetOrder[0]].cellData = {
    0: { 0: { v: marker, t: 1 }, 1: { v: 12, t: 2 }, 2: { f: "=SUM(B1:B2)", v: 30, t: 2 } },
    1: { 0: { v: "Retained second row", t: 1 }, 1: { v: 18, t: 2 } },
  };
  models.workbook.assertWorkbookDocument(workbook);
  const deck = models.deck.createDeckDocument(`owner-deck-${randomBytes(12).toString("hex")}`, `${marker} deck`);
  const page = deck.model.pages[0];
  page.id = "owner-page-1";
  page.notes = `${marker} retained speaker notes`;
  page.elements = [
    { id: "owner-slide-text", type: "text", x: 48, y: 48, width: 800, height: 100, rotation: 0, opacity: 1,
      text: marker, fontFamily: "Arial", fontSize: 28, color: "#112233", bold: true, italic: false,
      underline: false, align: "left", verticalAlign: "top" },
    { id: "owner-slide-shape", type: "shape", x: 48, y: 180, width: 240, height: 140, rotation: 10, opacity: 0.8,
      shape: "rectangle", fill: "#008877", stroke: "#004433", strokeWidth: 2 },
  ];
  models.deck.validateDeckDocument(deck);
  return [workbook, deck];
}

function validateOfficeRecord(input, models) {
  const record = models.officeRecord.readOfficeRecord(input);
  if (record.kind === "workbook") models.workbook.assertWorkbookDocument(record.nativeDocument);
  else models.deck.validateDeckDocument(record.nativeDocument);
  return record;
}

async function seedOfficeDocument(context, scope_token, nativeDocument, models) {
  const document = models.officeRecord.officeRecordForWrite(nativeDocument, null);
  const operation_id = `owner-${document.kind}-op-${randomBytes(12).toString("hex")}`;
  const saved = await ownerMutation(context, "notebook_native_command", "notebook.commit", { scope_token, operation_id,
    document_id: document.id, expected_revision: null, document, draft_id: null, draft_generation: null });
  const record = validateOfficeRecord(saved.document, models);
  requireFact(saved.receipt?.operation_id === operation_id && saved.receipt.document_id === document.id
    && saved.receipt.revision === 1 && record.revision === 1
    && saved.receipt.updated_at === record.updatedAt, "new_notebook_office_commit_not_confirmed");
  assert.deepEqual(record, { ...document, revision: 1, updatedAt: saved.receipt.updated_at });
  return { document: record, receipt: saved.receipt,
    native_format: new TextDecoder().decode(models.officeNative.encodeNativeOfficeDocument(nativeDocument)) };
}

async function readOfficeDocument(context, scope_token, expected, models) {
  const document = validateOfficeRecord(await notebookCall(context, "notebook.get", { scope_token,
    document_id: expected.document.id }), models);
  assert.deepEqual(document, expected.document);
  assert.deepEqual(JSON.parse(new TextDecoder().decode(models.officeNative.encodeNativeOfficeDocument(document.nativeDocument))),
    JSON.parse(expected.native_format));
  const operation = await notebookCall(context, "notebook.operation_get", { scope_token, operation_id: expected.receipt.operation_id });
  assert.deepEqual(operation, { document: expected.document, receipt: expected.receipt });
  return { document, receipt: operation.receipt, original_operation_queried_not_replayed: true };
}

async function seedNotebook(context, owner, marker, models) {
  const scope_token = await notebookScope(context, owner);
  const document = models.notebook.newDocument(marker, { header: [{ value: "Native owner header" }],
    main: [{ id: "owner-text", value: marker, extension: { exact_owner_payload: { marker, retained: [1, "two", true] } } }],
    footer: [{ value: "Native owner footer" }] });
  const operation_id = `owner-document-${randomBytes(12).toString("hex")}`;
  const saved = await ownerMutation(context, "notebook_native_command", "notebook.commit", { scope_token, operation_id, document_id: document.id,
    expected_revision: null, document, draft_id: null, draft_generation: null });
  models.notebook.validateDocument(saved.document);
  requireFact(saved.receipt.operation_id === operation_id && saved.receipt.document_id === document.id
    && saved.receipt.revision === 1 && saved.document.revision === 1, "new_notebook_commit_not_confirmed");
  const template = models.notebook.validateTemplate({ id: `owner-template-${randomBytes(12).toString("hex")}`,
    name: `${marker} template`, createdAt: document.updatedAt, page: clone(document.page), content: clone(document.content) });
  const template_operation_id = `owner-template-op-${randomBytes(12).toString("hex")}`;
  const templateResult = await ownerMutation(context, "notebook_native_command", "notebook.template_commit", { scope_token,
    operation_id: template_operation_id, template_id: template.id, expected_revision: null, template });
  const draft = clone(saved.document); draft.title = `${marker} unsaved checkpoint`; draft.content.main.push({ value: "Uncommitted generation 7" });
  models.notebook.validateDocument(draft);
  const checkpoint = await ownerMutation(context, "notebook_native_command", "notebook.checkpoint_put", { scope_token,
    instance_id: `owner-instance-${randomBytes(12).toString("hex")}`, draft_id: `owner-draft-${randomBytes(12).toString("hex")}`,
    document_id: document.id, expected_checkpoint_revision: null, base_revision: saved.receipt.revision, generation: 7, document: draft });
  requireFact(templateResult.revision === 1 && checkpoint.revision === 1 && checkpoint.generation === 7, "new_notebook_draft_or_template_not_confirmed");
  const office = {};
  for (const nativeDocument of officeDocuments(marker, models)) {
    office[nativeDocument.kind] = await seedOfficeDocument(context, scope_token, nativeDocument, models);
  }
  return { accepted_auth_epoch: scope_token.auth_epoch, document: saved.document, receipt: saved.receipt,
    native_format: models.notebook.encodeNative(saved.document), template: templateResult, template_operation_id, checkpoint, office };
}

async function readNotebook(context, owner, expected, models, reopened) {
  const scope_token = await notebookScope(context, owner);
  if (reopened) requireFact(scope_token.auth_epoch !== expected.accepted_auth_epoch, "new_notebook_original_auth_scope_not_reopened");
  const document = await notebookCall(context, "notebook.get", { scope_token, document_id: expected.document.id });
  models.notebook.validateDocument(document);
  assert.deepEqual(document, expected.document);
  assert.equal(models.notebook.encodeNative(document), expected.native_format);
  const operation = await notebookCall(context, "notebook.operation_get", { scope_token, operation_id: expected.receipt.operation_id });
  assert.deepEqual(operation, { document: expected.document, receipt: expected.receipt });
  const templates = await notebookCall(context, "notebook.templates_list", { scope_token });
  assert.deepEqual(templates.find((item) => item.id === expected.template.id), expected.template);
  assert.deepEqual(await notebookCall(context, "notebook.operation_get", { scope_token, operation_id: expected.template_operation_id }), expected.template);
  const checkpoints = await notebookCall(context, "notebook.checkpoint_get", { scope_token, instance_id: expected.checkpoint.instance_id });
  assert.deepEqual(checkpoints.find((item) => item.draft_id === expected.checkpoint.draft_id), expected.checkpoint);
  requireFact(document.title !== expected.checkpoint.document.title, "new_notebook_checkpoint_was_silently_committed");
  const office = {};
  for (const kind of ["workbook", "deck"]) office[kind] = await readOfficeDocument(context, scope_token, expected.office[kind], models);
  return { owner: "yichen.notebook", store_version: 2, document, receipt: operation.receipt,
    template: expected.template, checkpoint: expected.checkpoint, office, original_operation_queried_not_replayed: true };
}

function managedNotebookGate(context) {
  contextKey(context);
  requireFact([context.paths.workspace, context.paths.fixtureRoot, context.paths.installation, context.paths.data, context.paths.root]
    .every((path) => /^i:\\/i.test(resolve(path))), "cpu_speech_i_drive_fixture_required");
  const report = context.report, registration = report?.managed_registration;
  requireFact(report?.kind === "internal_release_managed_notebook_update" && report.managed_source?.attempt_claim?.sha256
    && report.raw_worker_derivation?.status === "verified_metadata_and_inventory_projection"
    && Number.isSafeInteger(registration?.initial_identity_count) && registration.initial_identity_count >= 1
    && registration.identity_count_after === registration.initial_identity_count + 1 && registration.normal_formal_device === true
    && registration.password_persisted === false && registration.original_identity_relogin_claimed === false
    && registration.person_id === context.identity.person_id && registration.device_id === context.identity.device_id,
  "managed_notebook_normal_new_identity_required");
}

export async function seedManagedUpdateNotebook(context, { models = null } = {}) {
  managedNotebookGate(context);
  requireFact(!managedNotebookContexts.has(context), "managed_notebook_already_attempted_no_replay");
  const state = { phase: "started" }; managedNotebookContexts.set(context, state);
  const owner = await nativeOwnerScope(context);
  requireFact(owner.build_id === context.report.seals.baseline_build && owner.workspace_id === context.report.managed_registration.workspace_id,
    "managed_notebook_source_owner_mismatch");
  models ??= await loadNativeOwnerModels();
  const scope = await notebookScope(context, owner), marker = `INTERNAL_MANAGED_NOTEBOOK_${randomBytes(12).toString("hex")}`;
  const document = models.notebook.newDocument(marker, { header: [], main: [{ value: marker }], footer: [] });
  const operation_id = `managed-notebook-${randomBytes(12).toString("hex")}`;
  context.report.counters.notebook_commits++;
  const saved = await ownerMutation(context, "notebook_native_command", "notebook.commit", { scope_token: scope, operation_id,
    document_id: document.id, expected_revision: null, document, draft_id: null, draft_generation: null });
  models.notebook.validateDocument(saved.document);
  requireFact(saved.receipt?.operation_id === operation_id && saved.receipt.document_id === document.id
    && saved.receipt.revision === 1 && saved.document.revision === 1, "managed_notebook_commit_not_confirmed");
  const actual = await notebookCall(context, "notebook.get", { scope_token: scope, document_id: document.id });
  const operation = await notebookCall(context, "notebook.operation_get", { scope_token: scope, operation_id });
  requireFact(isDeepStrictEqual(actual, saved.document) && isDeepStrictEqual(operation, saved), "managed_notebook_source_readback_changed");
  const before = { schema_version: 1, kind: "internal_release_managed_notebook_readback", phase: "before_upgrade", status: "passed",
    auth_mode: "normal", new_identity_only: true, normal_identity: owner, source_build_id: owner.build_id,
    target_build_id: context.report.seals.candidate_build, document: actual, receipt: saved.receipt,
    native_format_sha256: digest(models.notebook.encodeNative(actual)), auth_epoch_sha256: digest(scope.auth_epoch),
    original_operation_queried_not_replayed: true, model_chat_calls: 0, notebook_commits: 1 };
  const path = join(context.paths.root, "managed-notebook-before.json"), bytes = Buffer.from(JSON.stringify(before, null, 2) + "\n");
  await writeFile(path, bytes, { flag: "wx" });
  Object.assign(state, { phase: "before_verified", before, reference: { path, sha256: digest(bytes) } });
  return before;
}

export async function readManagedUpdateNotebook(context, { models = null } = {}) {
  managedNotebookGate(context);
  const state = managedNotebookContexts.get(context);
  requireFact(state?.phase === "before_verified", "managed_notebook_before_required_no_replay");
  state.phase = "after_attempted";
  requireFact(digest(await readFile(state.reference.path)) === state.reference.sha256, "managed_notebook_before_changed");
  const owner = await nativeOwnerScope(context), before = state.before;
  requireFact(owner.build_id === before.target_build_id && ["person_id", "device_id", "workspace_id"].every((key) => owner[key] === before.normal_identity[key])
    && isDeepStrictEqual(owner.process, context.report.updated_process), "managed_notebook_target_owner_changed");
  const scope = await notebookScope(context, owner);
  const actual = await notebookCall(context, "notebook.get", { scope_token: scope, document_id: before.document.id });
  const operation = await notebookCall(context, "notebook.operation_get", { scope_token: scope, operation_id: before.receipt.operation_id });
  const observed = { normal_identity: owner, document: actual, operation, auth_epoch_sha256: digest(scope.auth_epoch) };
  const observedPath = join(context.paths.root, "managed-notebook-after-observed.json");
  await writeFile(observedPath, JSON.stringify(observed, null, 2) + "\n", { flag: "wx" });
  models ??= await loadNativeOwnerModels();
  requireFact(observed.auth_epoch_sha256 !== before.auth_epoch_sha256, "managed_notebook_auth_scope_not_reopened");
  models.notebook.validateDocument(actual);
  requireFact(isDeepStrictEqual(actual, before.document) && digest(models.notebook.encodeNative(actual)) === before.native_format_sha256
    && isDeepStrictEqual(operation, { document: before.document, receipt: before.receipt }), "managed_notebook_target_content_or_operation_changed");
  const after = { ...before, phase: "after_upgrade", normal_identity: owner, before_receipt: clone(state.reference),
    auth_epoch_sha256: observed.auth_epoch_sha256, new_auth_epoch: true, same_new_identity: true,
    observed_artifact: { path: observedPath, sha256: digest(JSON.stringify(observed, null, 2) + "\n") } };
  await writeFile(join(context.paths.root, "managed-notebook-after.json"), JSON.stringify(after, null, 2) + "\n", { flag: "wx" });
  state.phase = "after_verified";
  return after;
}

async function seedMedia(context, owner, marker) {
  const scope = { expected_person_id: owner.person_id, expected_workspace_id: owner.workspace_id };
  const before = await context.call("multimedia_playlists_load", "multimedia.playlists.load", scope);
  requireFact(before.schema_version === 1 && before.revision === 0 && before.playlists.length === 0, "media_owner_not_fresh");
  const nonce = randomBytes(12).toString("hex");
  // Preserve a nonempty unavailable reference without claiming resource registration or playback.
  const playlist = { id: `owner-playlist-${nonce}`, name: marker, entries: [{
    id: `owner-media-${nonce}`, ref: { kind: "local", resourceId: "9007199254740991", itemId: `unavailable-${nonce}` },
    title: marker, subtitle: "Synthetic unavailable reference; persistence only", availability: "unavailable",
  }] };
  const first = await ownerMutation(context, "multimedia_playlists_save", "multimedia.playlists.save", { ...scope, expected_revision: 0, playlists: [playlist] });
  requireFact(first.schema_version === 1 && first.revision === 1, "media_first_slot_not_confirmed");
  playlist.name = `${marker} second committed generation`;
  const second = await ownerMutation(context, "multimedia_playlists_save", "multimedia.playlists.save", { ...scope, expected_revision: first.revision, playlists: [playlist] });
  requireFact(second.schema_version === 1 && second.revision === 2, "media_second_slot_not_confirmed");
  assert.deepEqual(second.playlists, [playlist]);
  return second;
}

function educationStore(context, instanceId, models, readOnly = false) {
  const root = `instances/i-${digest(instanceId)}/reading-session-v1`;
  const payload = (path) => ({ contract_version: 1, component_id: "yichen.research_reader", instance_id: instanceId, relative_path: `${root}/${path}` });
  return models.document.createUserDataDocumentStore({
    read: async (path) => {
      const result = await context.call("component_user_data_read", "component.user_data.read", payload(path));
      return result.bytes === null ? null : Uint8Array.from(result.bytes);
    },
    list: async (path) => (await context.call("component_user_data_list", "component.user_data.list", payload(path))).entries,
    atomicReplace: async (path, bytes) => {
      requireFact(!readOnly, "education_readback_write_forbidden");
      const result = await ownerMutation(context, "component_user_data_atomic_replace", "component.user_data.atomic_replace", { ...payload(path), bytes });
      requireFact(result.applied === true, "education_native_write_not_confirmed");
    },
    delete: async (path) => {
      requireFact(!readOnly, "education_readback_delete_forbidden");
      await ownerMutation(context, "component_user_data_delete", "component.user_data.delete", payload(path));
    },
  });
}

function educationController(context, instanceId, models, store) {
  const componentId = "yichen.research_reader";
  const outOfScope = async () => { throw new Error("owner_readback.education_operation_out_of_scope"); };
  let handoff;
  const diagnostics = [];
  const observe = async (input) => { diagnostics.push(clone(input)); };
  const runtime = models.author.createComponentAuthorRuntimePortCore(componentId, instanceId, {
    backend: {
      status: () => context.call("component_instance_status_get", "component.instance_status_get", { instance_id: instanceId }),
      publishStatus: (_instance, expected_runtime_revision, status) => ownerMutation(context, "component_instance_status_publish", "component.instance_status_publish", { instance_id: instanceId, expected_runtime_revision, status }),
      content: () => context.call("component_content_get", "component.content_get", { contract_version: 1, instance_id: instanceId }),
      publishContent: (_component, _instance, expected_revision, document, applied_patch_ids) => ownerMutation(context, "component_content_publish", "component.content_publish", {
        contract_version: 1, component_id: componentId, instance_id: instanceId, expected_revision, document, applied_patch_ids }),
      rejectContentPatch: outOfScope, pullCommands: outOfScope, acknowledgeCommand: outOfScope,
      subscribeCommands: outOfScope, subscribeContentPatches: outOfScope, writeFile: outOfScope,
    },
    services: { registerProjectionHandoff: (_component, _instance, handler) => { handoff = handler; return () => { handoff = null; }; },
      acquireInstanceResource: outOfScope, acquireInstanceService: outOfScope },
    diagnostics: { diagnosticTraceId: () => undefined, notifyYichenDiagnostic: (input) => { diagnostics.push(clone(input)); },
      recordYichenDiagnostic: observe, recordYichenDiagnosticWithoutNotification: observe },
  });
  const controller = new models.reader.ResearchReaderController(runtime, {
    store, requestId: () => `owner-reader-${randomBytes(8).toString("hex")}`,
    schedule: (callback, ms) => setTimeout(callback, ms), cancel: clearTimeout,
    workbench: { taskSubmit: outOfScope, taskGet: outOfScope, taskList: outOfScope, taskCancel: outOfScope,
      terminalReportPull: outOfScope, terminalReportAck: outOfScope }, prepareSource: outOfScope, openPackage: outOfScope, savePackage: outOfScope,
  });
  return { controller, diagnostics, handoff: () => handoff?.({ reason: "refresh", resourceDisposition: "transfer", executionDisposition: "continue" }) };
}

async function seedEducation(context, owner, marker, models) {
  const before = await context.call("component_instance_list", "component.instance_list", {});
  const catalog = await context.call("component_catalog", "component.catalog", {});
  requireFact(catalog.components.some((entry) => entry.component_id === "yichen.research_reader" && entry.enabled), "education_author_not_available");
  const created = await ownerMutation(context, "component_instance_create", "component.instance_create", { catalog: catalog.catalog, component_id: "yichen.research_reader" });
  const instance = created.instance;
  requireFact(created.status === "created" && instance?.component_id === "yichen.research_reader"
    && instance.person_id === owner.person_id && instance.workspace_id === owner.workspace_id
    && !before.instances.some((entry) => entry.instance_id === instance.instance_id), "education_fresh_native_instance_required");
  const nativeStatus = await context.call("component_instance_status_get", "component.instance_status_get", { instance_id: instance.instance_id });
  requireFact(nativeStatus.status === null, "education_instance_already_has_a_writer");
  const store = educationStore(context, instance.instance_id, models);
  const probe = educationController(context, instance.instance_id, models, store);
  try {
    await probe.controller.initialize();
    await probe.controller.useDemo("textbook");
    probe.controller.navigate("visual_novel");
    probe.controller.act({ type: "advance" });
    probe.controller.act({ type: "settings", patch: { fontSize: 20 } });
    probe.controller.act({ type: "bookmark", label: marker });
    probe.controller.setQuestionDraft(`${marker} retained question draft`);
    probe.controller.setTaskDraft({ ...probe.controller.getSnapshot().taskDraft, goal: `${marker} retained reading goal` });
    probe.controller.pauseProjection();
    await probe.controller.retrySave();
    await probe.handoff();
    const expected = models.reader.serializeReaderState(probe.controller.getSnapshot());
    const stored = await store.load();
    requireFact(stored.bytes !== null && !stored.recovered && stored.revision >= 2, "education_persistent_document_not_confirmed");
    assert.deepEqual(stored.bytes, expected);
    const state = JSON.parse(new TextDecoder().decode(expected));
    requireFact(state.reading.package.meta.synthetic === true && state.reading.session.bookmarks.length === 1
      && state.reading.session.settings.fontSize === 20 && state.reading.page === "visual_novel"
      && state.questionDraft.includes(marker), "education_real_progress_not_seeded");
    await probe.controller.dispose();
    requireFact(probe.diagnostics.length === 0, "education_controller_diagnostic_failure");
    return { instance_id: instance.instance_id, revision: stored.revision, state };
  } catch (error) {
    // Stop only presentation timers. Never dispose/flush/retry an uncertain save.
    probe.controller.pauseProjection();
    throw error;
  }
}

async function readEducation(context, owner, expected, models) {
  const list = await context.call("component_instance_list", "component.instance_list", {});
  const instance = list.instances.find((entry) => entry.instance_id === expected.instance_id);
  requireFact(instance?.component_id === "yichen.research_reader" && instance.person_id === owner.person_id
    && instance.workspace_id === owner.workspace_id, "education_original_instance_not_restored");
  const stored = await educationStore(context, expected.instance_id, models, true).load();
  requireFact(stored.bytes !== null && !stored.recovered && stored.revision === expected.revision, "education_original_document_not_restored");
  const initial = educationController(context, expected.instance_id, models, null).controller.getSnapshot();
  const parsed = models.reader.parseReaderState(stored.bytes, initial);
  const state = JSON.parse(new TextDecoder().decode(models.reader.serializeReaderState(parsed)));
  assert.deepEqual(state, expected.state);
  return { owner: "yichen.research_reader", document_owner: "yichen.component_user_data.document",
    instance_id: expected.instance_id, document_revision: stored.revision, validated_state: state,
    native_instance_restored_not_recreated: true, ai_calls: 0 };
}

export async function seedNativePersistentOwners(context) {
  const key = contextKey(context);
  requireFact(!nativeSeeds.has(key), "native_owner_seed_already_attempted_no_replay");
  const state = { phase: "seed_started" }; nativeSeeds.set(key, state);
  context.nativeOwnerState = state;
  try {
    const owner = await nativeOwnerScope(context);
    const models = await loadNativeOwnerModels();
    const marker = `NATIVE_OWNER_${randomBytes(12).toString("hex")}`;
    state.owner = owner;
    state.notebook = await seedNotebook(context, owner, marker, models);
    state.media = await seedMedia(context, owner, marker);
    state.education = await seedEducation(context, owner, marker, models);
    state.phase = "seed_completed";
    const readback = await readNativePersistentOwners(context, state, "seed_readback");
    return { state, evidence: readback };
  } catch (error) { state.phase = "held_no_replay"; throw error; }
}

export async function recoverNativeOwnersFromCommittedIntents(context) {
  const owner = await nativeOwnerScope(context), models = await loadNativeOwnerModels();
  const rows = (await readFile(join(context.paths.root, "native-persistent-owner-intents.jsonl"), "utf8"))
    .trim().split(/\r?\n/).map((line) => JSON.parse(line));
  const scope_token = await notebookScope(context, owner);
  const state = context.nativeOwnerState = { phase: "read_only_intent_recovery", owner,
    reconstruction: "Original recorded intents and normal operation receipts; not recovery of a private module Map." };
  const commits = rows.filter((row) => row.command === "notebook.commit");
  requireFact(commits.length === 3, "original_native_commit_intents_missing");
  const office = {};
  let main;
  for (const { intent } of commits) {
    const saved = await notebookCall(context, "notebook.operation_get", { scope_token, operation_id: intent.operation_id });
    requireFact(saved.receipt?.operation_id === intent.operation_id && saved.receipt.document_id === intent.document_id
      && saved.receipt.revision === 1, "original_native_commit_receipt_missing");
    assert.deepEqual(saved.document, { ...intent.document, revision: 1, updatedAt: saved.receipt.updated_at });
    if (saved.document.kind === "workbook" || saved.document.kind === "deck") {
      const document = validateOfficeRecord(saved.document, models);
      office[document.kind] = { document, receipt: saved.receipt,
        native_format: new TextDecoder().decode(models.officeNative.encodeNativeOfficeDocument(document.nativeDocument)) };
    } else {
      models.notebook.validateDocument(saved.document); main = saved;
    }
  }
  requireFact(main && office.workbook && office.deck, "original_native_documents_missing");
  const templateIntent = rows.find((row) => row.command === "notebook.template_commit")?.intent;
  const checkpointIntent = rows.find((row) => row.command === "notebook.checkpoint_put")?.intent;
  requireFact(templateIntent && checkpointIntent, "original_native_template_checkpoint_intent_missing");
  const template = await notebookCall(context, "notebook.operation_get", { scope_token, operation_id: templateIntent.operation_id });
  assert.deepEqual(template, { id: templateIntent.template_id, revision: 1, template: templateIntent.template });
  const checkpoints = await notebookCall(context, "notebook.checkpoint_get", { scope_token, instance_id: checkpointIntent.instance_id });
  const checkpoint = checkpoints.find((entry) => entry.draft_id === checkpointIntent.draft_id);
  requireFact(checkpoint?.revision === 1, "original_native_checkpoint_missing");
  for (const key of ["instance_id", "draft_id", "document_id", "base_revision", "generation", "document"])
    assert.deepEqual(checkpoint[key], checkpointIntent[key]);
  state.notebook = { accepted_auth_epoch: scope_token.auth_epoch, document: main.document, receipt: main.receipt,
    native_format: models.notebook.encodeNative(main.document), template, template_operation_id: templateIntent.operation_id, checkpoint, office };
  const saves = rows.filter((row) => row.command === "multimedia.playlists.save");
  requireFact(saves.length === 2 && saves[0].intent.expected_revision === 0 && saves[1].intent.expected_revision === 1,
    "original_media_generations_missing");
  state.media = await context.call("multimedia_playlists_load", "multimedia.playlists.load",
    { expected_person_id: owner.person_id, expected_workspace_id: owner.workspace_id });
  requireFact(state.media.schema_version === 1 && state.media.revision === 2, "original_media_revision_changed");
  assert.deepEqual(state.media.playlists, saves[1].intent.playlists);
  const writes = rows.filter((row) => row.command === "component.user_data.atomic_replace").map((row) => row.intent);
  const instanceId = writes[0]?.instance_id;
  requireFact(instanceId && writes.every((intent) => intent.instance_id === instanceId && intent.component_id === "yichen.research_reader"),
    "original_education_instance_intents_missing");
  for (const intent of new Map(writes.map((entry) => [entry.relative_path, entry])).values()) {
    const file = await context.call("component_user_data_read", "component.user_data.read", { contract_version: 1,
      component_id: intent.component_id, instance_id: intent.instance_id, relative_path: intent.relative_path });
    requireFact(Array.isArray(file.bytes) && file.bytes.length === intent.body_byte_length
      && digest(Buffer.from(file.bytes)) === intent.body_sha256, "original_education_committed_bytes_changed");
  }
  const stored = await educationStore(context, instanceId, models, true).load();
  requireFact(stored.bytes !== null && !stored.recovered && stored.revision >= 2, "original_education_document_missing");
  const initial = educationController(context, instanceId, models, null).controller.getSnapshot();
  const parsed = models.reader.parseReaderState(stored.bytes, initial);
  state.education = { instance_id: instanceId, revision: stored.revision,
    state: JSON.parse(new TextDecoder().decode(models.reader.serializeReaderState(parsed))) };
  state.phase = "seed_completed";
  const evidence = await readNativePersistentOwners(context, state, "seed_readback");
  return { state, evidence };
}

export async function readNativePersistentOwners(context, expected, phase = "after_upgrade") {
  requireFact(["seed_readback", "after_reopen", "after_upgrade"].includes(phase)
    && expected?.phase === "seed_completed", "native_original_seed_required");
  const owner = await nativeOwnerScope(context);
  assert.deepEqual({ person_id: owner.person_id, device_id: owner.device_id, workspace_id: owner.workspace_id },
    { person_id: expected.owner.person_id, device_id: expected.owner.device_id, workspace_id: expected.owner.workspace_id });
  const reopened = phase !== "seed_readback";
  if (reopened) requireFact(owner.process.pid !== expected.owner.process.pid
    || owner.process.creation_ticks_utc !== expected.owner.process.creation_ticks_utc, "native_owner_original_process_not_reopened");
  const models = await loadNativeOwnerModels();
  const notebook = await readNotebook(context, owner, expected.notebook, models, reopened);
  const media = await context.call("multimedia_playlists_load", "multimedia.playlists.load", {
    expected_person_id: owner.person_id, expected_workspace_id: owner.workspace_id });
  assert.deepEqual(media, expected.media);
  const education = await readEducation(context, owner, expected.education, models);
  return { kind: "native_persistent_owner_readback", version: 1, phase, status: "passed", identity: owner,
    notebook, multimedia: { owner: "yichen.multimedia", native_snapshot: media, two_native_committed_generations: true,
      media_entries_seeded: media.playlists.reduce((count, playlist) => count + playlist.entries.length, 0), media_reference_reresolution_proven: false }, education,
    limits: ["Synthetic native business payloads, not real personal data.", "Nonempty unavailable media reference preserves its codec; no real resource registration, re-resolution or decoder claim.",
      "Office preserves workbook cells/formulas and deck text/shapes/notes through native owner records; no editor, recalculation, rendering or export claim.",
      "Education uses the production controller and codecs with one headless native-backed writer; no AI or visual rendering claim.",
      "Unchanged owner schema only: not a cross-schema converter or failure-recovery acceptance."] };
}

function nativeOwnerSummary(evidence) {
  return { status: evidence.status, phase: evidence.phase, normal_identity: evidence.identity,
    notebook: { owner: evidence.notebook.owner, document_id: evidence.notebook.document.id,
      document_revision: evidence.notebook.document.revision, receipt_operation_id: evidence.notebook.receipt.operation_id,
      template_id: evidence.notebook.template.id, checkpoint_draft_id: evidence.notebook.checkpoint.draft_id,
      checkpoint_generation: evidence.notebook.checkpoint.generation, original_operation_queried_not_replayed: true,
      office: Object.fromEntries(Object.entries(evidence.notebook.office).map(([kind, entry]) => [kind, {
        kind: entry.document.kind, document_id: entry.document.id, document_revision: entry.document.revision,
        receipt_operation_id: entry.receipt.operation_id, original_operation_queried_not_replayed: true,
      }])) },
    multimedia: { owner: evidence.multimedia.owner, revision: evidence.multimedia.native_snapshot.revision,
      playlist_count: evidence.multimedia.native_snapshot.playlists.length,
      media_entries_seeded: evidence.multimedia.media_entries_seeded, media_reference_reresolution_proven: false },
    education: { owner: evidence.education.owner, document_owner: evidence.education.document_owner,
      instance_id: evidence.education.instance_id, document_revision: evidence.education.document_revision,
      bookmarks: evidence.education.validated_state.reading.session.bookmarks.length,
      font_size: evidence.education.validated_state.reading.session.settings.fontSize,
      native_instance_restored_not_recreated: true, ai_calls: 0 }, limits: evidence.limits };
}

async function nativeOwnerArtifact(context, phase, evidence) {
  const path = join(context.paths.root, `native-persistent-owners-${phase}.json`);
  await writeFile(path, JSON.stringify(evidence, null, 2) + "\n", { flag: "wx" });
  return path;
}

export async function afterReopen(context) {
  const state = instances.get(contextKey(context));
  requireFact(state?.phase === "seed_completed" && state.nativeOwners?.phase === "seed_completed"
    && state.nativeReopenAttempted !== true, "native_original_seed_required");
  state.nativeReopenAttempted = true;
  const evidence = await readNativePersistentOwners(context, state.nativeOwners, "after_reopen");
  state.lastReopenedProcess = evidence.identity.process;
  return { ...nativeOwnerSummary(evidence), owner_response_artifact: await nativeOwnerArtifact(context, "reopen", evidence) };
}

export function specimen(nonce) {
  requireFact(/^[a-f0-9]{24}$/.test(nonce), "nonce_invalid");
  const marker = `OWNER_RELEASE_${nonce}`;
  return {
    marker, source_query: `${marker} INTERNAL_OWNER_PHASE=seed`,
    note: `${marker}: verify this nonempty note and the learned read-only method after the internal release update.`,
    definition: {
      protocol_id: `synthetic.internal_owner_${nonce}`, protocol_name: "Internal release continuity method",
      version: "1.0.0", description: `${marker}: read the nonempty active note through its original read-only tool owner.`,
      repair_notes: `${marker}: retain this exact immutable method; never substitute a later head.`,
      entry_node: "list", nodes: [
        { node_id: "list", node_type: "tool", title: "Read active note",
          interface_ref: { kind: "tool", ref_id: "xsy.notebook.active_note_read" } },
        { node_id: "done", node_type: "output", title: "Done", instruction: "SYNTHETIC_OWNER_METHOD_EXECUTED" },
      ], bindings: [{ from_node: "list", to_node: "done" }],
    },
  };
}

export function assertOnlyLocalChannel(catalog, expected = null) {
  requireFact(Array.isArray(catalog?.channels) && catalog.channels.every((channel) => typeof channel?.enabled === "boolean"),
    "model_channel_catalog_invalid");
  const enabled = catalog.channels.filter((channel) => channel.enabled);
  if (expected === null) requireFact(enabled.length === 0, "preexisting_enabled_model_channel_refused");
  else {
    requireFact(enabled.length === 1, "nonfixture_enabled_model_channel_refused");
    const channel = enabled[0]; let endpoint;
    try { endpoint = new URL(channel.base_url); } catch { throw new Error("owner_readback.model_channel_not_loopback"); }
    requireFact(endpoint.protocol === "http:" && endpoint.hostname === "127.0.0.1" && !endpoint.username && !endpoint.password
      && !endpoint.search && !endpoint.hash && endpoint.pathname === "/v1" && channel.base_url === expected.base_url
      && channel.channel_id === expected.channel_id && channel.adapter === "openai"
      && channel.provider_id === "synthetic_internal_owner" && channel.auth_kind === "bearer"
      && channel.models?.length === 1 && channel.models[0].model_id === MODEL && channel.models[0].provider_model === MODEL,
    "model_channel_not_exact_fixture");
  }
  return { enabled_channel_count: enabled.length, enabled_nonfixture_channel_count: 0,
    real_model_provider_routes_permitted: false };
}

const CPU_DEFAULT_FIELDS = ["channel_id", "provider_id", "adapter", "channel_role", "enabled", "base_url", "auth_kind",
  "max_concurrent", "headers", "models", "options"];
const CPU_DEFAULT_PATH = "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json";
const CHANNEL_PUBLIC_METADATA_FIELDS = ["api_key_present", "api_key_configured", "credential_ref", "credential_ref_present",
  "credential_ready", "credential_source", "display_name", "local_voice_catalog", "local_runtime_binary_modes"];

function assertChannelPublicMetadata(channel) {
  requireFact(channel && typeof channel === "object" && !Array.isArray(channel)
    && Object.keys(channel).every((field) => [...CPU_DEFAULT_FIELDS, ...CHANNEL_PUBLIC_METADATA_FIELDS].includes(field)),
  "default_unknown_snapshot_field");
  if (Object.hasOwn(channel, "local_runtime_binary_modes")) {
    const modes = channel.local_runtime_binary_modes;
    requireFact(channel.channel_id === CPU_SPEECH_CHANNEL && channel.adapter === "gpt_sovits_minimal"
      && (modes === null || Array.isArray(modes) && modes.length > 0 && modes.length <= 3
        && new Set(modes).size === modes.length && modes.every((mode) => ["cpu_fp32", "gpu_fp32", "gpu_fp16"].includes(mode))),
    "default_local_runtime_binary_modes_invalid");
  }
}

export function cpuDefaultTemplateProjection(raw) {
  requireFact(Array.isArray(raw?.channels) && raw.channels.length > 0, "cpu_default_catalog_invalid");
  const original = [];
  const channels = raw.channels.map((value) => {
    requireFact(Object.keys(value).every((field) => [...CPU_DEFAULT_FIELDS, "api_key", "credential_ref"].includes(field)), "cpu_default_unknown_configuration_field");
    requireFact(!value.api_key && !value.credential_ref && typeof value.enabled === "boolean" && Array.isArray(value.models),
      "cpu_default_catalog_has_credentials_or_invalid_models");
    const channel = normalizeModelSets(savedFields(value, CPU_DEFAULT_FIELDS));
    requireFact(CPU_DEFAULT_FIELDS.every((field) => Object.hasOwn(channel, field)), "cpu_default_catalog_fields_missing");
    original.push(clone(channel));
    if (channel.models.length && channel.options.configuration_state === "missing_model"
      && !["local_speech", "local_placeholder", "gpt_sovits_minimal"].includes(channel.adapter)) delete channel.options.configuration_state;
    // This is ConfigStore.load_channels' ordinary-app availability projection, not provider reachability.
    channel.enabled = channel.models.length > 0 && !["missing_model", "unavailable"].includes(channel.options.configuration_state);
    return channel;
  });
  requireFact(new Set(channels.map((channel) => channel.channel_id)).size === channels.length, "cpu_default_catalog_duplicate");
  return { channels, original_channels: original };
}

export async function readInstalledCpuDefaultTemplates(context, source) {
  const installation = context.paths.installation, manifestPath = join(installation, "yichen-release-manifest.json");
  for (const path of [manifestPath, join(installation, CPU_DEFAULT_PATH)]) {
    const info = await lstat(path);
    requireFact(info.isFile() && !info.isSymbolicLink() && info.size > 0 && info.size <= (path === manifestPath ? 64 * 1024 * 1024 : MAX_REPLY)
      && nativePathKey(await realpath(path)) === nativePathKey(path), "cpu_default_source_path_invalid");
  }
  const manifestBytes = await readFile(manifestPath), manifest = JSON.parse(manifestBytes);
  requireFact(digest(manifestBytes) === source?.manifest_sha256 && manifest.build_id === source.build_id, "cpu_default_manifest_changed");
  const lock = manifest.program_files?.filter((row) => row.path === CPU_DEFAULT_PATH);
  const bytes = await readFile(join(installation, CPU_DEFAULT_PATH));
  requireFact(lock?.length === 1 && bytes.length === lock[0].size_bytes && digest(bytes) === lock[0].sha256, "cpu_default_payload_changed");
  return { ...cpuDefaultTemplateProjection(JSON.parse(bytes)), source: { path: join(installation, CPU_DEFAULT_PATH), sha256: digest(bytes),
    manifest_sha256: source.manifest_sha256, build_id: source.build_id } };
}

export function assertCpuDefaultTemplateCatalog(catalog, defaults, expected = null) {
  requireFact(Array.isArray(catalog?.channels) && Array.isArray(catalog.routes) && Array.isArray(defaults?.channels), "cpu_default_snapshot_invalid");
  catalog.channels.forEach(assertChannelPublicMetadata);
  const remaining = catalog.channels.filter((channel) => channel.channel_id !== expected?.channel_id);
  requireFact(remaining.length === defaults.channels.length && new Set(remaining.map((channel) => channel.channel_id)).size === remaining.length,
    "cpu_existing_channel_configuration_refused");
  const definitions = ownerRowMap(defaults.channels, (channel) => channel.channel_id);
  for (const channel of remaining) {
    requireFact(channel.api_key_present === false && channel.credential_ref_present === false && channel.credential_source === "none"
      && channel.api_key_configured !== true && !channel.api_key && !channel.credential_ref
      && channel.credential_ready === (channel.auth_kind === "none"), "cpu_existing_channel_credential_refused");
    requireFact(isDeepStrictEqual(normalizeModelSets(savedFields(channel, CPU_DEFAULT_FIELDS)), definitions[channel.channel_id]),
      "cpu_existing_channel_configuration_refused");
  }
  const fixture = catalog.channels.filter((channel) => channel.channel_id === expected?.channel_id);
  const guard = assertOnlyLocalChannel({ channels: fixture }, expected);
  if (expected) requireFact(fixture[0]?.api_key_present === true && fixture[0].credential_ref_present === false
    && fixture[0].credential_ready === true && fixture[0].credential_source === "direct_api_key" && !fixture[0].credential_ref,
  "cpu_fixture_credential_binding_invalid");
  const all = ownerRowMap(catalog.channels, (channel) => channel.channel_id), seen = new Set();
  for (const route of catalog.routes) {
    const channel = all[route.channel_id], model = channel?.models?.find((item) => item.model_id === route.model_id);
    const id = JSON.stringify([route.channel_id, route.model_id]);
    requireFact(model && !seen.has(id) && route.provider_model === model.provider_model && route.enabled === channel.enabled
      && route.credential_ready === channel.credential_ready && route.selectable === (channel.enabled && channel.credential_ready)
      && route.activatable === channel.credential_ready && route.credential_source === channel.credential_source,
    "cpu_model_route_binding_invalid");
    if (channel.channel_id !== expected?.channel_id && channel.auth_kind === "bearer") requireFact(route.selectable === false
      && route.credential_ready === false && route.unavailable_reason === "credential_missing", "cpu_external_model_route_refused");
    if (channel.channel_id !== expected?.channel_id && channel.auth_kind === "none") requireFact(
      ["local_placeholder", "local_speech", "gpt_sovits_minimal"].includes(channel.adapter), "cpu_nonlocal_unauthenticated_route_refused");
    seen.add(id);
  }
  requireFact(seen.size === catalog.channels.reduce((sum, channel) => sum + channel.models.length, 0), "cpu_model_route_inventory_incomplete");
  return { ...guard, enabled_channel_count: catalog.channels.filter((row) => row.enabled).length,
    enabled_nonfixture_channel_count: remaining.filter((row) => row.enabled).length, owned_enabled_channel_count: fixture.filter((row) => row.enabled).length,
    sealed_default_channel_count: remaining.length, enabled_default_channel_count: remaining.filter((row) => row.enabled).length,
    preexisting_credentials: false, routable_external_models: 0, default_configuration_exact: true };
}

export async function readUpgradeDefaultTemplates(context, side) {
  requireFact(["before", "after"].includes(side), "upgrade_default_side_invalid");
  const seals = context.report.seals;
  const buildId = seals?.[side === "before" ? "baseline_build" : "candidate_build"];
  const manifestSha = seals?.[side === "before" ? "baseline_manifest_sha256" : "candidate_manifest_sha256"];
  requireFact(/^[a-f0-9]{64}$/.test(buildId ?? "") && /^[a-f0-9]{64}$/.test(manifestSha ?? ""), "upgrade_default_seals_required");
  const owner = await nativeOwnerScope(context);
  requireFact(owner.build_id === buildId, "upgrade_default_current_side_build_changed");
  const defaults = await readInstalledCpuDefaultTemplates({ ...context, paths: { ...context.paths, installation: dirname(owner.process.executable) } },
    { build_id: buildId, manifest_sha256: manifestSha });
  const parts = ["sidecars", "beichen", owner.person_id, "runtime_state", "beichen_hub", "native_frontend.json"];
  let path = context.paths.data, absent = false;
  for (let index = -1; index < parts.length; index++) {
    if (index >= 0) path = join(path, parts[index]);
    try {
      const info = await lstat(path);
      requireFact(!info.isSymbolicLink() && nativePathKey(await realpath(path)) === nativePathKey(path)
        && (index === parts.length - 1 ? info.isFile() : info.isDirectory()), "upgrade_role_storage_path_invalid");
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      absent = true; break;
    }
  }
  return { ...defaults, side, role_storage: { absent, path: join(context.paths.data, ...parts),
    person_id: owner.person_id, device_id: owner.device_id, build_id: owner.build_id } };
}

function unconfiguredLocalRoleProjection(role, before, after, source, target) {
  if (!["tts", "stt"].includes(role) || before !== null) return false;
  const a = source?.role_storage, b = target?.role_storage;
  if (!(a?.absent === true && b?.absent === true && /^[a-f0-9]{64}$/.test(a.person_id ?? "")
    && /^[a-f0-9]{32}$/.test(a.device_id ?? "") && a.person_id === b.person_id && a.device_id === b.device_id
    && nativePathKey(a.path) === nativePathKey(b.path) && a.build_id === source.source?.build_id
    && b.build_id === target.source?.build_id)) return false;
  const channel = target.original_channels.find((row) => row.channel_id === `local_${role}`);
  const previous = source.original_channels.find((row) => row.channel_id === `local_${role}`);
  const projected = target.channels.find((row) => row.channel_id === `local_${role}`);
  const model = role === "tts" ? "vits_aishell3_zh_int8" : "sensevoice_zh_int8";
  return channel?.provider_id === "local" && channel.adapter === "local_placeholder" && channel.auth_kind === "none"
    && channel.channel_role === role && channel.enabled === false && projected?.enabled === true
    && channel.models.length === 1 && channel.models[0].model_id === model && isDeepStrictEqual(previous, channel)
    && isDeepStrictEqual(after, { enabled: false, channel_id: channel.channel_id, model_id: model });
}

export function assertUpgradeDefaultTemplateCatalog(catalog, defaults, expected = null) {
  const routeFields = ["channel_id", "provider_id", "adapter", "channel_role", "enabled", "max_concurrent", "credential_ready", "credential_source",
    "activatable", "selectable", "unavailable_reason", "model_id", "provider_model", "operations", "capabilities", "default_parameters"];
  requireFact(Array.isArray(defaults?.original_channels) && Array.isArray(catalog?.channels) && Array.isArray(catalog.routes)
    && catalog.routes.every((row) => Object.keys(row).every((field) => routeFields.includes(field))), "upgrade_default_unknown_snapshot_field");
  catalog.channels.forEach(assertChannelPublicMetadata);
  const chosen = defaults.channels.map((projected) => {
    const original = defaults.original_channels.find((row) => row.channel_id === projected.channel_id);
    const actual = catalog.channels.find((row) => row.channel_id === projected.channel_id);
    const definition = normalizeModelSets(savedFields(actual, CPU_DEFAULT_FIELDS));
    requireFact(original && (isDeepStrictEqual(definition, original) || isDeepStrictEqual(definition, projected)), "upgrade_default_definition_not_sealed");
    return definition;
  });
  const guard = assertCpuDefaultTemplateCatalog(catalog, { channels: chosen }, expected);
  for (const route of catalog.routes) {
    const channel = catalog.channels.find((row) => row.channel_id === route.channel_id);
    const model = channel.models.find((row) => row.model_id === route.model_id);
    const selectable = channel.enabled && channel.credential_ready;
    const exact = { channel_id: channel.channel_id, provider_id: channel.provider_id, adapter: channel.adapter, channel_role: channel.channel_role,
      enabled: channel.enabled, max_concurrent: channel.max_concurrent, credential_ready: channel.credential_ready,
      credential_source: channel.credential_source, activatable: channel.credential_ready, selectable,
      unavailable_reason: selectable ? null : !channel.credential_ready ? "credential_missing" : "channel_disabled",
      model_id: model.model_id, provider_model: model.provider_model, operations: [...model.operations].sort(),
      capabilities: [...model.capabilities].sort(), default_parameters: model.default_parameters };
    requireFact(isDeepStrictEqual(route, exact), "upgrade_model_route_projection_changed");
  }
  if (expected) {
    const fixture = catalog.channels.find((row) => row.channel_id === expected.channel_id);
    const exact = { channel_id: expected.channel_id, provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat", enabled: true,
      base_url: expected.base_url, auth_kind: "bearer", max_concurrent: 1, headers: {}, options: { api_variant: "openai_chat_completions" },
      models: [{ model_id: MODEL, provider_model: MODEL, operations: ["chat"], capabilities: ["tool_calling"], default_parameters: {} }] };
    requireFact(isDeepStrictEqual(normalizeModelSets(savedFields(fixture, CPU_DEFAULT_FIELDS)), exact), "upgrade_fixture_channel_configuration_changed");
  }
  return { ...guard, sealed_default_source: defaults.source,
    default_enabled_policy: "exact_sealed_original_or_formal_availability_projection_only" };
}

export function assertUpgradeModelRoles(settings, defaults, expected = null, originalRoles = null, originalDefaults = null) {
  const roles = settings?.roles, names = ["primary_chat", "vision", "tts", "stt", "embedding", "rerank"];
  requireFact(roles && Object.keys(roles).sort().join(",") === [...names].sort().join(","), "upgrade_model_role_shape_invalid");
  requireFact(isDeepStrictEqual(roles.primary_chat, expected ? { enabled: true, channel_id: expected.channel_id, model_id: MODEL } : null),
    "upgrade_existing_or_changed_primary_refused");
  for (const role of names.filter((name) => name !== "primary_chat")) {
    const binding = roles[role];
    if (binding === null) continue;
    const channel = defaults.original_channels.find((row) => row.channel_id === `local_${role}` && row.channel_role === role
      && ["local_placeholder", "local_speech"].includes(row.adapter));
    requireFact(["stt", "tts"].includes(role) && channel?.models.length === 1
      && isDeepStrictEqual(binding, { enabled: false, channel_id: channel.channel_id, model_id: channel.models[0].model_id }),
    "upgrade_nonfixture_active_or_custom_role_refused");
  }
  if (originalRoles) for (const role of names.filter((name) => name !== "primary_chat")) requireFact(
    isDeepStrictEqual(roles[role], originalRoles[role])
      || unconfiguredLocalRoleProjection(role, originalRoles[role], roles[role], originalDefaults, defaults),
    "upgrade_unrelated_role_binding_changed");
  return { primary_only_owned_fixture: expected !== null, other_active_model_roles: 0, disabled_local_defaults_preserved: true };
}

export function normalizeUpgradeDefaultAvailability(before, after, sourceDefaults, targetDefaults) {
  const comparison = clone(after), changes = [];
  const withoutEnabled = (row) => { const result = normalizeModelSets(savedFields(row, CPU_DEFAULT_FIELDS)); delete result.enabled; return result; };
  for (const source of sourceDefaults.original_channels) {
    const target = targetDefaults.original_channels.find((row) => row.channel_id === source.channel_id);
    const old = before.beichen.channels[source.channel_id], current = after.beichen.channels[source.channel_id];
    requireFact(target && old && current && isDeepStrictEqual(withoutEnabled(source), withoutEnabled(target))
      && isDeepStrictEqual(withoutEnabled(old), withoutEnabled(source)) && isDeepStrictEqual(withoutEnabled(current), withoutEnabled(target)),
    "upgrade_default_cross_side_configuration_changed");
    const sourceChoices = [source, sourceDefaults.channels.find((row) => row.channel_id === source.channel_id)];
    const targetChoices = [target, targetDefaults.channels.find((row) => row.channel_id === target.channel_id)];
    requireFact(sourceChoices.some((row) => isDeepStrictEqual(normalizeModelSets(savedFields(old, CPU_DEFAULT_FIELDS)), row))
      && targetChoices.some((row) => isDeepStrictEqual(normalizeModelSets(savedFields(current, CPU_DEFAULT_FIELDS)), row)),
    "upgrade_default_enabled_change_not_formal_projection");
    if (old.enabled !== current.enabled) {
      changes.push({ channel_id: source.channel_id, before: old.enabled, after: current.enabled, classification: "sealed_default_availability_projection_only" });
      comparison.beichen.channels[source.channel_id].enabled = old.enabled;
    }
  }
  if (before.beichen.roles && after.beichen.roles) for (const role of ["tts", "stt"]) {
    if (unconfiguredLocalRoleProjection(role, before.beichen.roles[role], after.beichen.roles[role], sourceDefaults, targetDefaults)) {
      changes.push({ role, before: null, after: clone(after.beichen.roles[role]),
        classification: "unconfigured_disabled_local_role_projection_only",
        storage_absence: { before: sourceDefaults.role_storage, after: targetDefaults.role_storage } });
      comparison.beichen.roles[role] = null;
    }
  }
  return { comparison, changes };
}

function userText(message) {
  if (typeof message?.content === "string") return message.content;
  return Array.isArray(message?.content) ? message.content.filter((part) => part?.type === "text")
    .map((part) => part.text).join("\n") : "";
}

function toolEnvelope(body, callId) {
  const found = body.messages.filter((message) => message?.role === "tool" && message.tool_call_id === callId);
  requireFact(found.length === 1 && typeof found[0].content === "string", "original_tool_result_missing");
  let value;
  try { value = JSON.parse(found[0].content); } catch { throw new Error("owner_readback.tool_result_invalid"); }
  const result = value?.result ?? value;
  requireFact(result && typeof result === "object" && Object.hasOwn(result, "output")
    && !result.error && !result.error_code && (result.status === undefined || result.status === "succeeded"),
  "tool_failed_or_unknown");
  return value;
}

export function toolOutput(body, callId) {
  const value = toolEnvelope(body, callId);
  return (value.result ?? value).output;
}

function noteFrom(output) {
  const matches = output?.fields?.filter((field) => field.field_key === FIELD);
  requireFact(matches?.length === 1, "note_field_missing");
  return matches[0];
}

function completedMethod(output, definition, expectedNote) {
  requireFact(output?.status === "completed" && output.protocol_id === definition.protocol_id
    && output.protocol_version === definition.version
    && typeof output.protocol_invocation_id === "string" && output.protocol_invocation_id.length > 0,
  "protocol_execution_not_completed");
  // The public owner deliberately withholds private node receipts; inspect its real business step instead.
  const originalStep = output.steps?.find((step) => step.title === definition.nodes[0].title && step.status === "completed");
  requireFact(originalStep, "original_tool_step_missing");
  const note = noteFrom(originalStep.output);
  requireFact(note.content === expectedNote.content && note.modified_at === expectedNote.modified_at, "original_tool_note_changed");
  return { protocol_invocation_id: output.protocol_invocation_id, protocol_version: output.protocol_version,
    completed_original_tool_step_count: 1, output_sha256: digest(output.output) };
}

const call = (id, name, argumentsValue) => ({ id, type: "function",
  function: { name, arguments: JSON.stringify(argumentsValue) } });
const describe = (id, name, targetKind = "tool") => call(id, "beichen_describe_capability", { name, target_kind: targetKind });
const SEED_TOOLS = ["beichen_sequence_create_protocol", "beichen_sequence_validate_protocol",
  "beichen_sequence_register_protocol", "xsy_active_note_set", "xsy_active_note_read"];
const READ_TOOLS = ["xsy_active_note_read", "xingshi_query", "xingshi_get_record"];
const TOOL_CAPABILITIES = { beichen_sequence_create_protocol: "beichen.sequence.create_protocol",
  beichen_sequence_validate_protocol: "beichen.sequence.validate_protocol", beichen_sequence_register_protocol: "beichen.sequence.register_protocol",
  xsy_active_note_set: "xsy.notebook.active_note_set", xsy_active_note_read: "xsy.notebook.active_note_read",
  xingshi_query: "beichen.xingshi.query_business", xingshi_get_record: "beichen.xingshi.get_business" };

export class OwnerModel {
  constructor(sample) {
    this.sample = clone(sample);
    this.steps = { seed: 0, readback: 0 };
    this.evidence = { seed: {}, readback: {} };
    this.sourceId = null;
    this.failed = false;
    this.audit = [];
    this.ownerResponses = { seed: {}, readback: {} };
  }

  output(body, callId) {
    const envelope = toolEnvelope(body, callId);
    const phase = callId.startsWith("seed-") ? "seed" : "readback";
    this.ownerResponses[phase][callId] = clone(envelope);
    return (envelope.result ?? envelope).output;
  }

  response(body) {
    try {
      requireFact(!this.failed && Array.isArray(body?.messages) && body.model === MODEL, "provider_scope_invalid");
      const text = userText(body.messages.findLast((item) => item?.role === "user"
        && (userText(item).includes(`${this.sample.marker} INTERNAL_OWNER_PHASE=readback`)
          || userText(item).includes(this.sample.source_query))));
      const phase = text.includes(`${this.sample.marker} INTERNAL_OWNER_PHASE=readback`) ? "readback"
        : text.includes(`${this.sample.marker} INTERNAL_OWNER_PHASE=seed`) ? "seed" : null;
      requireFact(phase !== null && (phase === "seed" || this.sourceId !== null), "provider_phase_invalid");
      const step = this.steps[phase];
      requireFact(step < (phase === "seed" ? 8 : 5), "provider_step_limit");
      const calls = this.calls(phase, step, body);
      const available = new Set((body.tools ?? []).filter((item) => item?.type === "function").map((item) => item.function?.name));
      requireFact(calls.every((item) => available.has(item.function.name)), "tool_not_disclosed");
      this.steps[phase]++;
      this.audit.push({ phase, step, input_bytes: Buffer.byteLength(JSON.stringify(body)),
        tools: calls.map((item) => item.function.name), final: calls.length === 0 });
      return { id: `internal-owner-${phase}-${step}`, object: "chat.completion", created: 1793001600, model: MODEL,
        choices: [{ index: 0, message: { role: "assistant", content: calls.length ? null : `SYNTHETIC_OWNER_${phase.toUpperCase()}_DONE`,
          ...(calls.length ? { tool_calls: calls } : {}) }, finish_reason: calls.length ? "tool_calls" : "stop" }],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } };
    } catch (error) {
      this.failed = true;
      this.failureCode = safeError(error);
      throw error;
    }
  }

  calls(phase, step, body) {
    const sample = this.sample;
    if (step === 0) return (phase === "seed" ? ["sequence", "notebook"] : ["sequence", "notebook", "xingshi"])
      .map((query) => call(`${phase}-discover-${query}`, "beichen_list_capabilities", { query }));
    if (step === 1) {
      for (const query of phase === "seed" ? ["sequence", "notebook"] : ["sequence", "notebook", "xingshi"])
        this.output(body, `${phase}-discover-${query}`);
      return [
        ...(phase === "seed" ? SEED_TOOLS : READ_TOOLS).map((name, index) => describe(`${phase}-describe-${index}`, name)),
        ...(phase === "readback" ? [describe("readback-describe-method", sample.definition.protocol_id, "ability_protocol")] : []),
      ];
    }
    if (phase === "seed") {
      if (step === 2) {
        const definitions = this.describedTools(body, "seed", SEED_TOOLS);
        const noteRead = definitions.get("xsy_active_note_read");
        requireFact(isDeepStrictEqual(noteRead.definition.input_schema?.properties, {})
          && noteRead.definition.input_schema?.additionalProperties === false, "note_read_contract_changed");
        sample.definition.nodes[0].interface_ref = { kind: "tool", ref_id: noteRead.content_pin.ref_id };
        sample.definition.nodes[0].metadata = { owner_binding: { kind: "tool", ref_id: noteRead.content_pin.ref_id,
          definition_hash: noteRead.content_pin.definition_hash } };
        return [call("seed-create", SEED_TOOLS[0], { definition: sample.definition }),
          call("seed-note", "xsy_active_note_set", { field_key: FIELD, content: sample.note })];
      }
      if (step === 3) {
        const created = this.output(body, "seed-create");
        this.output(body, "seed-note");
        requireFact(created?.protocol_id === sample.definition.protocol_id && created.version === "1.0.0"
          && created.state === "candidate" && created.registered === false && created.carried_materials_complete === true,
        "candidate_not_complete");
        this.evidence.seed.candidate_id = created.candidate_id;
        this.evidence.seed.material_manifest_sha256 = created.manifest_hash;
        return [call("seed-validate", SEED_TOOLS[1], { candidate_id: created.candidate_id }),
          call("seed-note-read", "xsy_active_note_read", {})];
      }
      if (step === 4) {
        requireFact(this.output(body, "seed-validate")?.valid === true, "candidate_not_validated");
        const note = noteFrom(this.output(body, "seed-note-read"));
        requireFact(note.content === sample.note, "note_write_readback_mismatch");
        this.evidence.seed.note = { field_key: FIELD, modified_at: note.modified_at,
          content_sha256: digest(note.content) };
        return [call("seed-register", SEED_TOOLS[2], { candidate_id: this.evidence.seed.candidate_id })];
      }
      if (step === 5) {
        const registered = this.output(body, "seed-register");
        requireFact(registered?.protocol_id === sample.definition.protocol_id && registered.version === "1.0.0"
          && registered.revision === 1 && registered.catalog_loaded === true, "protocol_not_registered");
        this.evidence.seed.registration = { registration_id: registered.registration_id,
          definition_hash: registered.definition_hash, revision: registered.revision, version: registered.version };
        return [describe("seed-describe-method", sample.definition.protocol_id, "ability_protocol")];
      }
      if (step === 6) {
        this.describedProtocol(body, "seed-describe-method");
        return [call("seed-run", "beichen_sequence_run_protocol", { protocol_id: sample.definition.protocol_id })];
      }
      this.evidence.seed.execution = completedMethod(this.output(body, "seed-run"), sample.definition,
        { content: sample.note, modified_at: this.evidence.seed.note.modified_at });
      return [];
    }
    if (step === 2) {
      this.describedTools(body, "readback", READ_TOOLS); this.describedProtocol(body, "readback-describe-method");
      return [call("readback-note", "xsy_active_note_read", {}),
        call("readback-query", "xingshi_query", { dataset: "formal_memory", query_text: sample.source_query, limit: 5, offset: 0 }),
        call("readback-run", "beichen_sequence_run_protocol", { protocol_id: sample.definition.protocol_id })];
    }
    if (step === 3) {
      const note = noteFrom(this.output(body, "readback-note"));
      requireFact(note.content === sample.note && note.modified_at === this.evidence.seed.note.modified_at,
        "note_changed_after_update");
      const records = this.output(body, "readback-query")?.records;
      requireFact(Array.isArray(records) && records.some((row) => row.record_id === this.sourceId), "old_memory_not_recalled");
      const record = records.find((row) => row.record_id === this.sourceId);
      requireFact(typeof record.modified_at === "string" && record.read_dataset === "formal_memory", "memory_read_guard_missing");
      this.evidence.readback.note = clone(this.evidence.seed.note);
      this.evidence.readback.execution = completedMethod(this.output(body, "readback-run"), sample.definition,
        { content: sample.note, modified_at: this.evidence.seed.note.modified_at });
      requireFact(this.evidence.readback.execution.protocol_invocation_id !== this.evidence.seed.execution.protocol_invocation_id,
        "protocol_invocation_replayed");
      return [call("readback-memory", "xingshi_get_record", { dataset: record.read_dataset, record_id: this.sourceId,
        modified_at: record.modified_at, byte_offset: 0, max_output_bytes: 32768 })];
    }
    const memory = this.output(body, "readback-memory");
    requireFact(memory?.record_id === this.sourceId && memory.next_offset === null
      && JSON.stringify(memory).includes(sample.source_query), "full_memory_readback_missing_source");
    this.evidence.readback.memory = { record_id: this.sourceId, exact_source_text_present: true,
      readback_sha256: digest(memory) };
    return [];
  }

  describedTools(body, phase, names) {
    return new Map(names.map((name, index) => {
      const result = this.output(body, `${phase}-describe-${index}`), expected = TOOL_CAPABILITIES[name];
      requireFact(result.target_kind === "tool" && result.definition?.capability_id === expected
        && result.definition.llm_name === name && result.definition.exposure_mode === "discoverable"
        && result.content_pin?.ref_id === expected && /^[a-f0-9]{64}$/.test(result.content_pin?.definition_hash ?? ""),
      "tool_definition_pin_invalid");
      return [name, result];
    }));
  }

  describedProtocol(body, callId) {
    const result = this.output(body, callId), definition = result.definition;
    requireFact(result.target_kind === "ability_protocol" && definition?.protocol_id === this.sample.definition.protocol_id
      && definition.version === "1.0.0" && definition.content_pin?.ref_id === definition.protocol_id
      && definition.content_pin.version === definition.version
      && definition.content_pin.definition_hash === this.evidence.seed.registration.definition_hash, "protocol_definition_pin_invalid");
  }
}

export async function startProvider(model, { reuse } = {}) {
  let port = 0;
  if (reuse) {
    let endpoint;
    try { endpoint = new URL(reuse.base_url); } catch { throw new Error("owner_readback.provider_reuse_binding_invalid"); }
    requireFact(endpoint.protocol === "http:" && endpoint.hostname === "127.0.0.1" && !endpoint.username && !endpoint.password
      && !endpoint.search && !endpoint.hash && endpoint.pathname === "/v1" && Number(endpoint.port) > 0
      && /^nonsecret-internal-owner-[a-f0-9]{48}$/.test(reuse.token ?? ""), "provider_reuse_binding_invalid");
    port = Number(endpoint.port);
  }
  const token = reuse?.token ?? `nonsecret-internal-owner-${randomBytes(24).toString("hex")}`;
  const server = createServer(async (request, response) => {
    try {
      requireFact(request.method === "POST" && request.url === "/v1/chat/completions"
        && request.headers.authorization === `Bearer ${token}`, "provider_http_scope_invalid");
      const chunks = []; let size = 0;
      for await (const chunk of request) {
        size += chunk.length; requireFact(size <= MAX_BODY, "provider_body_limit"); chunks.push(chunk);
      }
      const body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      const reply = model.response(body);
      if (body.stream === true) {
        const choice = reply.choices[0];
        const chunk = { id: reply.id, object: "chat.completion.chunk", created: reply.created, model: MODEL,
          choices: [{ index: 0, delta: { ...choice.message,
            ...(choice.message.tool_calls ? { tool_calls: choice.message.tool_calls.map((item, index) => ({ index, ...item })) } : {}) }, finish_reason: null }] };
        const final = { ...chunk, choices: [{ index: 0, delta: {}, finish_reason: choice.finish_reason }], usage: reply.usage };
        response.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });
        response.end(`data: ${JSON.stringify(chunk)}\n\ndata: ${JSON.stringify(final)}\n\ndata: [DONE]\n\n`);
      } else {
        response.writeHead(200, { "Content-Type": "application/json" }); response.end(JSON.stringify(reply));
      }
    } catch (error) {
      model.failed = true;
      model.failureCode ??= safeError(error);
      if (!response.headersSent) response.writeHead(409, { "Content-Type": "application/json" });
      response.end('{"error":{"message":"Synthetic owner scope or contract rejected","type":"invalid_request_error"}}');
    }
  });
  await new Promise((done, reject) => server.once("error", reject).listen(port, "127.0.0.1", done));
  let closing;
  const close = () => {
    closing ??= new Promise((done, reject) => {
      server.close((error) => error ? reject(error) : done());
      server.closeIdleConnections();
      // Only this verifier's loopback HTTP sockets, never any product process.
      server.closeAllConnections();
    });
    return closing;
  };
  const provider = { base_url: `http://127.0.0.1:${server.address().port}/v1`, token, close };
  ownedProviderResources.set(provider, { server, close });
  return provider;
}

/** Release only registered local fixture resources; keep seed/owner evidence intact. */
export async function closeOwnedVerificationResources(context) {
  const result = { schema_version: 1, kind: "verifier_owned_loopback_cleanup", status: "not_bound",
    product_lifecycle_actions: 0, replayed_business_actions: false, providers: [] };
  if (!context?.ownerState) return result;
  let state;
  try {
    state = instances.get(contextKey(context));
    requireFact(state === context.ownerState && isDeepStrictEqual(state.identity, context.identity), "cleanup_owner_state_not_proven");
  } catch (error) {
    result.status = "refused_or_unknown"; result.failure = safeError(error); return result;
  }
  result.status = "closed";
  for (const provider of new Set([state.provider, ...(state.closedProviders ?? [])])) {
    const resource = provider && ownedProviderResources.get(provider);
    const row = { kind: "owned_synthetic_loopback_http", status: "unknown" }; result.providers.push(row);
    if (!resource) { row.status = "refused_not_owned"; result.status = "refused_or_unknown"; continue; }
    try {
      await resource.close();
      row.listening = resource.server.listening;
      requireFact(row.listening === false, "cleanup_provider_release_unproven");
      row.status = "closed";
    } catch (error) { row.failure = safeError(error); result.status = "refused_or_unknown"; }
  }
  return result;
}

const HTTP_FAILURE_NAMES = new Set(["Error", "TypeError", "RangeError", "SyntaxError", "AbortError", "TimeoutError"]);
const HTTP_FAILURE_CODES = new Set(["ECONNRESET", "ECONNREFUSED", "ETIMEDOUT", "EPIPE", "ENOTFOUND", "EAI_AGAIN",
  "ERR_INVALID_URL", "ERR_STREAM_PREMATURE_CLOSE", "UND_ERR_SOCKET", "UND_ERR_HEADERS_TIMEOUT", "UND_ERR_BODY_TIMEOUT",
  "UND_ERR_CONNECT_TIMEOUT", "UND_ERR_ABORTED", "UND_ERR_DESTROYED", "UND_ERR_RES_CONTENT_LENGTH_MISMATCH",
  "UND_ERR_REQ_CONTENT_LENGTH_MISMATCH"]);

export async function jsonRequest(url, { method = "GET", headers = {}, body = undefined, journal } = {}) {
  const started = performance.now();
  const row = { method, path: new URL(url).pathname, outcome: "unknown", phase: "request_prepare" };
  journal?.push(row);
  try {
    const encoded = body === undefined ? undefined : JSON.stringify(body);
    row.phase = "fetch";
    const response = await fetch(url, { method, headers: { ...headers, ...(body === undefined ? {} : { "Content-Type": "application/json" }) },
      ...(body === undefined ? {} : { body: encoded }), redirect: "error", signal: AbortSignal.timeout(120_000) });
    row.http_status = response.status;
    row.phase = "response_body";
    const bytes = Buffer.from(await response.arrayBuffer());
    row.phase = "response_validate";
    requireFact(bytes.length <= MAX_REPLY, "response_limit");
    let value;
    try { value = JSON.parse(bytes.toString("utf8")); }
    catch { requireFact(response.ok, "request_rejected"); throw new Error("owner_readback.response_json_invalid"); }
    if (!response.ok) {
      const code = value?.error?.code ?? value?.error_code ?? value?.code ?? value?.error;
      if (typeof code === "string" && (/^[a-z][a-z0-9_.]{0,119}$/.test(code) || SOVITS_HTTP_ERROR_CODES.has(code))) row.code = code;
      row.outcome = "rejected";
      throw new Error("owner_readback.request_rejected");
    }
    row.outcome = "succeeded";
    row.phase = "completed";
    return value;
  } catch (error) {
    if (HTTP_FAILURE_NAMES.has(error?.name)) row.error_name = error.name;
    if (HTTP_FAILURE_CODES.has(error?.code)) row.error_code = error.code;
    if (HTTP_FAILURE_CODES.has(error?.cause?.code)) row.cause_code = error.cause.code;
    row.elapsed_ms = Math.round(performance.now() - started);
    const failure = /^owner_readback\.[a-z_]+$/.test(error?.message ?? "")
      ? error : new Error("owner_readback.transport_unknown_no_replay");
    throw Object.assign(failure, { httpObservation: clone(row) });
  } finally {
    row.elapsed_ms ??= Math.round(performance.now() - started);
  }
}

function originalOwnerReadRow(context) {
  const journal = context.report?.commands;
  const before = Array.isArray(journal) ? journal.length : -1;
  return () => before >= 0 && context.report?.commands === journal && journal.length === before + 1 ? journal[before] : null;
}

function matchesOwnerReadRejection(row, command, code, outcome, stage) {
  return code !== null && row?.command === command && row.code === code && row.outcome === outcome && row.stage === stage
    && !Object.hasOwn(row, "late_result") && row.timed_out !== true && row.timeout !== true;
}

function retryableOwnerFrontendRead(error, row, requireBoundJournal = false) {
  const command = "beichen.frontend_embed_info";
  const code = error?.message === `${command}: beichen.not_ready` ? "beichen.not_ready"
    : error?.message === `${command}: beichen.operation_busy` ? "beichen.operation_busy" : null;
  return error?.semantic === true && (error.commandBindingValid === false
    && matchesOwnerReadRejection(row, command, code, "rejected", "submitted")
    || code === "beichen.not_ready" && error.commandBindingValid === true
    && (!requireBoundJournal || matchesOwnerReadRejection(row, command, code, "failed", "completed")));
}

function retryableOwnerWorkbenchRead(error, row) {
  const command = "llm.management.providers.snapshot";
  const code = error?.message === `${command}: llm.workbench.not_ready` ? "llm.workbench.not_ready"
    : error?.message === `${command}: llm.workbench.runtime_unavailable` ? "llm.workbench.runtime_unavailable" : null;
  return error?.semantic === true && error.commandBindingValid === false
    && matchesOwnerReadRejection(row, command, code, "rejected", "submitted");
}

export async function waitForOwnerFrontend(context, { now = Date.now, pause = sleep, timeoutMs = 90_000 } = {}) {
  requireFact(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 90_000, "frontend_readiness_bound_invalid");
  const deadline = now() + timeoutMs;
  for (;;) {
    const originalRow = originalOwnerReadRow(context);
    try { return await context.call("beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false }); }
    catch (error) {
      if (!retryableOwnerFrontendRead(error, originalRow())) throw error;
      requireFact(now() < deadline, "frontend_readiness_timeout");
      await pause(Math.min(1000, deadline - now()));
    }
  }
}

export async function waitForOwnerWorkbench(context, { now = Date.now, pause = sleep, timeoutMs = 90_000 } = {}) {
  requireFact(Number.isInteger(timeoutMs) && timeoutMs > 0 && timeoutMs <= 90_000, "workbench_readiness_bound_invalid");
  const deadline = now() + timeoutMs;
  for (;;) {
    const originalRow = originalOwnerReadRow(context);
    try {
      return workbenchConfiguration(await context.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}));
    } catch (error) {
      // A missing/non-running runtime is not an empty or ready catalog.
      if (!retryableOwnerWorkbenchRead(error, originalRow())) throw error;
      requireFact(now() < deadline, "workbench_readiness_timeout");
      await pause(Math.min(1000, deadline - now()));
    }
  }
}

export async function observeUpgradeOwnerInitialization(context, phase, { now = () => performance.now(), pause = sleep } = {}) {
  requireFact(phase === "before_upgrade" || phase === "after_upgrade", "initialization_observation_phase_invalid");
  const owner = context.m00InitializationOwner;
  requireFact(/^[a-f0-9]{64}$/.test(owner?.person_id ?? "") && /^[a-f0-9]{32}$/.test(owner?.device_id ?? "")
    && /^[a-f0-9]{32}$/.test(owner?.personal_workspace_id ?? ""), "initialization_observation_owner_unbound");
  const { person_id, device_id, personal_workspace_id } = owner;
  const observations = context.report.owner_initialization ??= {};
  requireFact(!Object.hasOwn(observations, phase), "initialization_observation_already_attempted");
  const started = now(), deadline = started + 600_000;
  const observation = observations[phase] = { status: "observing", budget_ms: 600_000, ipc_max_ms: 10_000,
    product_startup_deadline: false, read_attempts: { frontend: 0, workbench: 0, identity: 0 } };
  const remaining = () => {
    const milliseconds = Math.floor(deadline - now());
    requireFact(milliseconds > 0, "initialization_observation_unsettled");
    return milliseconds;
  };
  const read = async (step, name, command, payload) => {
    observation.step = step;
    const timeoutMs = Math.min(10_000, remaining());
    observation.read_attempts[step]++;
    const value = await context.call(name, command, payload, { timeoutMs });
    remaining();
    return value;
  };
  const poll = async (step, name, command, payload, retryable) => {
    let backoff = 2000;
    for (;;) {
      const originalRow = originalOwnerReadRow(context);
      try { return await read(step, name, command, payload); }
      catch (error) {
        if (!retryable(error, originalRow())) throw error;
        await pause(Math.min(backoff, remaining()));
        backoff = Math.min(8000, backoff * 2);
      }
    }
  };
  try {
    const frontend = await poll("frontend", "beichen_frontend_embed_info", "beichen.frontend_embed_info", { force: false },
      (error, row) => retryableOwnerFrontendRead(error, row, true));
    requireFact(typeof frontend?.url === "string", "frontend_invalid");
    const workbench = workbenchConfiguration(await poll("workbench", "llm_workbench_provider_management_snapshot",
      "llm.management.providers.snapshot", {}, retryableOwnerWorkbenchRead));
    // The caller already pinned this App and its roots. Recheck auth after the wait, before any owner write.
    const auth = await read("identity", "identity_auth_status", "identity.auth_status", {});
    requireFact(auth?.phase === "authenticated" && auth.session_kind === "formal_device" && auth.person_id === person_id
      && auth.device_id === device_id && auth.personal_workspace_id === personal_workspace_id, "native_owner_identity_mismatch");
    observation.status = "ready";
    return { frontend, workbench };
  } catch (error) {
    observation.status = error?.message === "owner_readback.initialization_observation_unsettled" ? "unsettled" : "stopped_no_retry";
    throw error;
  } finally {
    observation.elapsed_ms = Math.round(now() - started);
  }
}

async function ownerFrontendGrant(context, observedFrontend) {
  const info = observedFrontend === undefined ? await waitForOwnerFrontend(context) : observedFrontend;
  let frontend;
  try { frontend = new URL(info.url); } catch { throw new Error("owner_readback.frontend_invalid"); }
  const embed = new URLSearchParams(frontend.hash.slice(1)).get("access_token");
  requireFact(frontend.protocol === "http:" && frontend.hostname === "127.0.0.1" && !frontend.username && !frontend.password
    && /^[a-f0-9]{64}$/.test(embed ?? ""), "frontend_invalid");
  return { frontend, embed };
}

async function productPorts(context, { cpuSpeech = false, managedPrimary = null, observedFrontend } = {}) {
  const { frontend, embed } = await ownerFrontendGrant(context, observedFrontend);
  const endpoint = JSON.parse(await readFile(join(context.paths.data, "system", "agent-bridge", "endpoint.json"), "utf8"));
  requireFact(Number.isInteger(endpoint.port) && endpoint.port > 0 && endpoint.port <= 65535
    && /^[a-f0-9]{64}$/.test(endpoint.token ?? ""), "bridge_endpoint_invalid");
  const frontReads = new Set(["/api/settings", "/api/llm/channels", "/api/sequence", "/api/hub/settings?include_prompt_preview=false",
    "/api/module01/settings", "/api/memes"]);
  const frontWrites = new Set(["/api/llm/channels", "/api/settings", "/api/memes/mutate"]);
  if (cpuSpeech) for (const path of ["/api/llm/sovits/references/import", "/api/test/speech/synthesize"]) frontWrites.add(path);
  const bridgeReads = new Set(["/api/agent/v1/xingshi/formal/notebook"]);
  const bridgeWrites = new Set(["/api/agent/v1/beichen/conversation/send", "/api/agent/v1/beichen/conversation/terminal-pull",
    "/api/agent/v1/beichen/conversation/terminal-ack", "/api/agent/v1/xingshi/formal/business-query"]);
  const journal = context.report.owner_http_commands ??= [];
  const front = (path, body) => {
    requireFact((body === undefined ? frontReads : frontWrites).has(path), "frontend_operation_out_of_scope");
    if (cpuSpeech && body !== undefined) {
      let permitted = false;
      if (path === "/api/llm/sovits/references/import") permitted = body.voice_id === "official-base" && body.file_name === "reference.wav"
        && typeof body.content_base64 === "string" && body.content_base64.length > 0 && body.content_base64.length <= 4 * Math.ceil(8 * 1024 * 1024 / 3)
        && isDeepStrictEqual(Object.keys(body).sort(), ["content_base64", "file_name", "voice_id"]);
      if (path === "/api/llm/channels") permitted = body.channel_id === CPU_SPEECH_CHANNEL && body.original_channel_id === CPU_SPEECH_CHANNEL
        && body.adapter === "gpt_sovits_minimal" && body.channel_role === "tts" && body.enabled === true && body.api_key === ""
        && body.options?.voice === "official-base" && body.options.mode === "cpu_fp32" && body.options.num_threads === 4
        && /^references\/reference-[a-f0-9]{32}\.wav$/.test(body.options.references?.["official-base"]?.audio ?? "")
        && body.options.references["official-base"].text === CPU_SPEECH_REFERENCE_TEXT && body.options.references["official-base"].language === "zh";
      if (path === "/api/settings") permitted = Object.keys(body).length === 1 && Object.keys(body.roles ?? {}).length === 1
        && body.roles.tts?.channel_id === CPU_SPEECH_CHANNEL && body.roles.tts.enabled === true
        && typeof body.roles.tts.model_id === "string"
        && isDeepStrictEqual(Object.keys(body.roles.tts).sort(), ["channel_id", "enabled", "model_id"]);
      if (path === "/api/test/speech/synthesize") permitted = Object.keys(body).length === 1 && CPU_SPEECH_TEXTS.includes(body.text);
      if (managedPrimary && path === "/api/llm/channels") permitted ||= isDeepStrictEqual(body, managedCpuPrimaryChannel(managedPrimary.id, managedPrimary.provider));
      if (managedPrimary && path === "/api/settings") permitted ||= isDeepStrictEqual(body, { roles: { primary_chat: {
        enabled: true, channel_id: managedPrimary.id, model_id: MODEL } } });
      requireFact(permitted, "cpu_speech_operation_out_of_scope");
    }
    if (path === "/api/memes/mutate") requireFact(body?.operation === "category.create" && body.enabled === true
      && /^owner_[a-f0-9]{24}$/.test(body.name ?? "") && Number.isSafeInteger(body.expected_revision) && body.expected_revision >= 0
      && isDeepStrictEqual(Object.keys(body).sort(), ["enabled", "expected_revision", "name", "operation"]),
    "meme_owner_mutation_out_of_scope");
    return jsonRequest(new URL(path, frontend.origin), { method: body === undefined ? "GET" : "POST",
      headers: { "X-Yichen-Embed-Token": embed }, body, journal });
  };
  const bridge = async (path, body) => {
    requireFact((body === undefined ? bridgeReads : bridgeWrites).has(path), "bridge_operation_out_of_scope");
    const reply = await jsonRequest(`http://127.0.0.1:${endpoint.port}${path}`, { method: body === undefined ? "GET" : "POST",
      headers: { Authorization: `Bearer ${endpoint.token}` }, body, journal });
    requireFact(reply.ok === true && Object.hasOwn(reply, "data"), "bridge_rejected");
    return reply.data;
  };
  return { front, bridge, ...(cpuSpeech ? { download: (generated) => downloadInstalledSpeechAttachment(frontend, embed, generated, journal) } : {}) };
}

async function sharedSpeechPorts(context) {
  const { frontend, embed } = await ownerFrontendGrant(context);
  const journal = context.report.owner_http_commands ??= [];
  const peer = context.peer;
  const request = (path, body) => {
    requireFact(context.peer === peer && peer.exitRequested === false, "shared_sovits_original_scope_required");
    return jsonRequest(new URL(path, frontend.origin), { method: body === undefined ? "GET" : "POST",
      headers: { "X-Yichen-Embed-Token": embed }, body, journal });
  };
  return { catalog: () => request("/api/llm/channels"), settings: () => request("/api/settings"),
    check: () => request("/api/llm/sovits/dependencies/check", {}),
    configure: (body) => request("/api/llm/channels", body),
    synthesize: (text) => request("/api/test/speech/synthesize", { text }),
    download: (attachment) => downloadInstalledSpeechAttachment(frontend, embed, attachment, journal) };
}

function validateSpeechAttachment(generated) {
  requireFact(/^att_[a-f0-9]{32}$/.test(generated?.attachment_id ?? "") && generated.media_type === "audio"
    && ["audio/wav", "audio/x-wav"].includes(generated.mime_type) && Number.isSafeInteger(generated.size_bytes)
    && generated.size_bytes >= 44 && generated.size_bytes <= CPU_SPEECH_MAX_AUDIO_BYTES
    && typeof generated.file_name === "string" && /^[^\\/:\x00-\x1f]{1,255}\.wav$/i.test(generated.file_name)
    && generated.content_url === `/api/test/attachments/${generated.attachment_id}`, "cpu_speech_attachment_invalid");
}

export async function downloadInstalledSpeechAttachment(frontend, embed, generated, journal) {
  validateSpeechAttachment(generated);
  const origin = new URL(frontend);
  requireFact(origin.protocol === "http:" && origin.hostname === "127.0.0.1" && !origin.username && !origin.password
    && /^[a-f0-9]{64}$/.test(embed ?? ""), "cpu_speech_download_origin_invalid");
  const row = { method: "GET", path: generated.content_url, outcome: "unknown" };
  journal?.push(row);
  let response;
  try {
    response = await fetch(new URL(generated.content_url, origin.origin), { method: "GET", redirect: "error",
      headers: { "X-Yichen-Embed-Token": embed }, signal: AbortSignal.timeout(120_000) });
    row.http_status = response.status;
    requireFact(response.status === 200 && ["audio/wav", "audio/x-wav"].includes((response.headers.get("Content-Type") ?? "").split(";")[0]),
      "cpu_speech_download_rejected");
    const length = response.headers.get("Content-Length");
    requireFact(length === null || /^\d{1,8}$/.test(length) && Number(length) === generated.size_bytes,
      "cpu_speech_download_size_invalid");
    requireFact(response.body, "cpu_speech_download_empty");
    const reader = response.body.getReader(), chunks = [];
    let bytes = 0;
    try {
      for (;;) {
        const chunk = await reader.read();
        if (chunk.done) break;
        bytes += chunk.value.byteLength;
        requireFact(bytes <= generated.size_bytes, "cpu_speech_download_size_invalid");
        chunks.push(Buffer.from(chunk.value));
      }
      requireFact(bytes === generated.size_bytes, "cpu_speech_download_size_invalid");
    } catch (error) { await reader.cancel().catch(() => {}); throw error; }
    finally { reader.releaseLock(); }
    row.outcome = "succeeded";
    return Buffer.concat(chunks, bytes);
  } catch (error) {
    if (response?.body && !response.body.locked) await response.body.cancel().catch(() => {});
    if (/^owner_readback\./.test(error?.message ?? "")) throw error;
    throw new Error("owner_readback.cpu_speech_download_unknown_no_replay");
  }
}

export function installedSpeechWaveMetrics(bytes) {
  requireFact(Buffer.isBuffer(bytes) && bytes.length >= 44 && bytes.length <= CPU_SPEECH_MAX_AUDIO_BYTES
    && bytes.toString("ascii", 0, 4) === "RIFF" && bytes.toString("ascii", 8, 12) === "WAVE"
    && bytes.readUInt32LE(4) + 8 === bytes.length, "cpu_speech_wav_invalid");
  let offset = 12, format = null, data = null, count = 0;
  while (offset < bytes.length) {
    requireFact(++count <= 64 && offset + 8 <= bytes.length, "cpu_speech_wav_invalid");
    const kind = bytes.toString("ascii", offset, offset + 4), size = bytes.readUInt32LE(offset + 4), start = offset + 8;
    requireFact(start + size + (size & 1) <= bytes.length, "cpu_speech_wav_invalid");
    if (kind === "fmt ") {
      requireFact(format === null && size >= 16, "cpu_speech_wav_invalid");
      format = bytes.subarray(start, start + size);
    } else if (kind === "data") {
      requireFact(data === null, "cpu_speech_wav_invalid");
      data = bytes.subarray(start, start + size);
    }
    offset = start + size + (size & 1);
  }
  requireFact(format && data && format.readUInt16LE(0) === 1 && format.readUInt16LE(2) === 1
    && format.readUInt32LE(4) === 32000 && format.readUInt32LE(8) === 64000 && format.readUInt16LE(12) === 2
    && format.readUInt16LE(14) === 16 && data.length > 0 && data.length % 2 === 0, "cpu_speech_wav_format_invalid");
  let nonzero = 0, peak = 0, squares = 0;
  for (let index = 0; index < data.length; index += 2) {
    const value = data.readInt16LE(index);
    if (value !== 0) nonzero++;
    peak = Math.max(peak, Math.abs(value)); squares += value * value;
  }
  requireFact(nonzero > 0, "cpu_speech_wav_silent");
  return { channels: 1, sample_rate: 32000, bits_per_sample: 16, frames: data.length / 2, seconds: data.length / 64000,
    pcm_data_bytes: data.length, nonzero_samples: nonzero, peak_normalized: peak / 32768,
    rms_normalized: Math.sqrt(squares / (data.length / 2)) / 32768, pcm_sha256: digest(data) };
}

export function ownerConversationRequestId(phase) {
  requireFact(phase === "seed" || phase === "readback", "conversation_phase_invalid");
  return `conversation-internal-owner-${phase}-${randomBytes(12).toString("hex")}`;
}

export function validateOwnerConversationTerminal(delivery, intent) {
  requireFact(delivery?.delivery_id === intent.request_id && delivery.session_id === intent.session_id
    && Array.isArray(delivery.updates) && delivery.updates.length > 0
    && delivery.updates.every((update) => update.request_id === intent.request_id)
    && delivery.updates.at(-1).kind === "completed", "conversation_terminal_not_completed");
}

async function conversation(ports, model, phase, identity, context) {
  const requestId = model.requestIds?.[phase] ?? ownerConversationRequestId(phase);
  requireFact(new RegExp(`^conversation-internal-owner-${phase}-[a-f0-9]{24}$`).test(requestId), "conversation_request_binding_invalid");
  const intent = { phase, request_id: requestId, session_id: `internal-owner-${phase}-${requestId.slice(-24)}`, stage: "send_dispatch_attempted" };
  const journal = join(context.paths.root, "owner-conversation-intents.jsonl");
  if (!context.report.owner_conversation_intents) {
    await writeFile(journal, "", { flag: "wx" }); context.report.owner_conversation_intents = [];
  }
  context.report.owner_conversation_intents.push(intent);
  (model.conversationIntents ??= []).push(intent);
  const record = async (stage) => { intent.stage = stage; await appendFile(journal, JSON.stringify(intent) + "\n"); };
  const text = `${phase === "seed" ? model.sample.source_query : `${model.sample.marker} INTERNAL_OWNER_PHASE=readback`}\n`
    + (phase === "seed" ? "Synthetic local release acceptance. Keep one nonempty temporary memo. Learn, validate, register and call the declared read-only protocol through ordinary progressive disclosure. No scripts, MCP, external messages or other changes."
      : "Synthetic local release acceptance. Recall and fully read the earlier seed input. Read the unchanged memo and call the exact already registered protocol once. Do not recreate or re-register anything.");
  await record("send_dispatch_attempted");
  const accepted = await ports.bridge("/api/agent/v1/beichen/conversation/send", { request_id: requestId, session_id: intent.session_id, text });
  requireFact(accepted.request_id === requestId, "conversation_not_accepted");
  await record("accepted");
  const deadline = Date.now() + 180_000;
  let delivery = null;
  for (let attempt = 0; Date.now() < deadline; attempt++) {
    const result = await ports.bridge("/api/agent/v1/beichen/conversation/terminal-pull", { request_id: requestId });
    if (result.delivery) { delivery = result.delivery; break; }
    requireFact(!model.failed, "synthetic_provider_failed");
    await sleep(Math.min(1000 * (attempt + 1), 5000));
  }
  validateOwnerConversationTerminal(delivery, intent);
  requireFact(model.steps[phase] === (phase === "seed" ? 8 : 5) && !model.failed, "model_owner_evidence_incomplete");
  await record("terminal_completed");
  const ack = await ports.bridge("/api/agent/v1/beichen/conversation/terminal-ack", { delivery_id: requestId });
  requireFact(ack.acknowledged === true, "terminal_not_acknowledged");
  await record("acknowledged");
  return { request_id: requestId, terminal: "completed", acknowledged: true,
    local_provider_calls: model.steps[phase], real_provider_calls: 0 };
}

export async function candidateInventory(root) {
  const canonical = await realpath(root);
  requireFact(!(await lstat(root)).isSymbolicLink(), "candidate_link_rejected");
  const inventory = [];
  async function visit(directory) {
    for (const name of (await readdir(directory)).sort()) {
      const path = join(directory, name); const info = await lstat(path);
      requireFact(!info.isSymbolicLink() && (info.isDirectory() || info.isFile()), "candidate_file_type_rejected");
      requireFact((await realpath(path)).startsWith(canonical + sep), "candidate_path_escape");
      if (info.isDirectory()) await visit(path);
      else {
        requireFact(info.size <= 1024 * 1024 && inventory.length < 64, "candidate_material_limit");
        const bytes = await readFile(path);
        inventory.push({ path: relative(root, path).split(sep).join("/"), bytes: bytes.length, sha256: digest(bytes) });
      }
    }
  }
  await visit(root);
  requireFact(["PROTOCOL.md", "protocol.json", "candidate_manifest.json", "portable_manifest.json"]
    .every((name) => inventory.some((item) => item.path === name)), "candidate_materials_incomplete");
  return inventory;
}

function candidateRoot(context, candidateId) {
  requireFact(typeof candidateId === "string" && candidateId === basename(candidateId) && !candidateId.startsWith(".")
    && !candidateId.includes("\\") && !candidateId.includes("/"), "candidate_id_invalid");
  return join(context.paths.data, "sidecars", "beichen", context.identity.person_id, "runtime_state", "beichen_hub",
    "sequence_standard_author", "candidates", candidateId);
}

async function sourceRecord(ports, query, awaitIngest = false) {
  for (let attempt = 0; attempt < (awaitIngest ? 4 : 1); attempt++) {
    const result = await ports.bridge("/api/agent/v1/xingshi/formal/business-query", {
      dataset: "formal_memory", query_text: query, limit: 5, offset: 0, max_output_bytes: 40_960 });
    requireFact(Array.isArray(result.records) && result.records.length <= 1, "source_memory_not_unique");
    if (result.records.length === 1) {
      requireFact(typeof result.records[0].record_id === "string", "source_memory_id_missing");
      return result.records[0];
    }
    // Only an empty read is awaited; failed commands and all writes are never replayed.
    if (awaitIngest && attempt < 3) await sleep([1000, 2000, 5000][attempt]);
  }
  throw new Error("owner_readback.nonempty_source_memory_not_visible");
}

function registeredCatalog(catalog, sample) {
  const items = catalog.protocols?.filter((item) => item.protocol_id === sample.definition.protocol_id);
  requireFact(items?.length === 1 && items[0].version === "1.0.0"
    && items[0].metadata?.standard_registration_revision === 1, "registered_protocol_catalog_missing");
  return { protocol_id: items[0].protocol_id, version: items[0].version,
    revision: items[0].metadata.standard_registration_revision, definition_sha256: digest(items[0]) };
}

function contextKey(context) {
  requireFact(typeof context?.call === "function" && /^[a-f0-9]{64}$/.test(context.identity?.person_id ?? "")
    && /^[a-f0-9]{32}$/.test(context.identity?.device_id ?? "") && typeof context.paths?.data === "string"
    && typeof context.paths?.root === "string" && typeof context.paths?.fixtureRoot === "string"
    && typeof context.paths?.workspace === "string", "normal_identity_runner_context_required");
  const validation = resolve(context.paths.workspace, ".validation");
  const fixture = resolve(context.paths.fixtureRoot);
  requireFact(fixture.startsWith(validation + sep) && resolve(context.paths.root).startsWith(validation + sep)
    && resolve(context.paths.installation) === join(fixture, "installed-baseline")
    && resolve(context.paths.data) === join(fixture, "installed-baseline", "data"), "fresh_fixture_data_scope_required");
  return resolve(context.paths.data).toLowerCase();
}

async function persist(context, phase, report) {
  await writeFile(join(context.paths.root, `owner-readback-${phase}.json`), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  return report;
}

async function ownerArtifact(context, phase, responses) {
  const path = join(context.paths.root, `owner-readback-${phase}-owner-responses.json`);
  await writeFile(path, JSON.stringify({ kind: "original_synthetic_owner_responses", version: 1,
    phase, responses }, null, 2) + "\n", { flag: "wx" });
  return path;
}

const savedFields = (value, names) => Object.fromEntries(names.filter((name) => Object.hasOwn(value ?? {}, name))
  .map((name) => [name, clone(value[name])]));

function normalizeModelSets(result) {
  // ModelSpec declares these as sets; JSON order can change across App processes.
  if (Array.isArray(result.models)) for (const model of result.models)
    for (const key of ["operations", "capabilities"]) if (Array.isArray(model[key])) model[key].sort();
  return result;
}

const savedChannel = (value) => normalizeModelSets(savedFields(value, SETTINGS_CHANNEL_FIELDS));

function ownerRowMap(rows, identify) {
  requireFact(Array.isArray(rows), "saved_owner_rows_invalid");
  const entries = rows.map((row) => [identify(row), clone(row)]);
  requireFact(entries.every(([id]) => typeof id === "string" && id.length > 0)
    && new Set(entries.map(([id]) => id)).size === entries.length, "saved_owner_row_identity_invalid");
  return Object.fromEntries(entries.sort(([left], [right]) => left.localeCompare(right)));
}

function workbenchConfiguration(snapshot) {
  requireFact(snapshot?.schema_version === "2.0" && Number.isSafeInteger(snapshot.catalog_revision)
    && snapshot.catalog_revision >= 1 && /^[a-f0-9]{64}$/.test(snapshot.catalog_sha256 ?? "")
    && Array.isArray(snapshot.channels) && snapshot.channels.length <= 256, "saved_workbench_snapshot_invalid");
  return { schema_version: snapshot.schema_version, catalog_revision: snapshot.catalog_revision, catalog_sha256: snapshot.catalog_sha256,
    channels: ownerRowMap(snapshot.channels.map((row) => {
      requireFact(row.channel && !Object.hasOwn(row.channel, "api_key") && !Object.hasOwn(row, "credential_value"),
        "saved_workbench_secret_projection_invalid");
      return { channel: normalizeModelSets(clone(row.channel)), credential: row.credential === null ? null
        : savedFields(row.credential, ["credential_ref", "credential_present", "masked_tail", "generation"]) };
    }), (row) => row.channel.channel_id) };
}

const SAVED_TABLE_ACCESS = "xingshi.formal.external_access";
const SAVED_TABLE_ACCESS_UNKNOWN = `${SAVED_TABLE_ACCESS}_unknown`;
const SAVED_TABLE_ACCESS_CHANGED = `${SAVED_TABLE_ACCESS}_changed`;
const SAVED_TABLE_WAIT_MS = 120_000;
const SAVED_TABLE_OBSERVATION_IPC_MS = 10_000;
const isNativeReadCode = (code) => typeof code === "string" && /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$/.test(code)
  && code.length <= 120 && !code.startsWith("test.");

function savedTableReadRejection(error, row, command, dataset) {
  const code = typeof row?.code === "string" && error?.message === `${command}: ${row.code}` ? row.code : null;
  const nativeReply = error?.semantic === true && (
    error.commandBindingValid === false && matchesOwnerReadRejection(row, command, code, "rejected", "submitted")
    || error.commandBindingValid === true && matchesOwnerReadRejection(row, command, code, "failed", "completed"));
  const unknown = error?.semantic === false && error.commandBindingValid === false && row?.command === command
    && row.outcome === "unknown" && !Object.hasOwn(row, "late_result");
  const timedOut = unknown && row.stage === "timed_out_unknown" && code === "test.native_outcome_unknown";
  const transport = unknown && row.stage === "submitted" && error.message === `${command}: test.native_transport_or_unknown`;
  const nativeCode = nativeReply && isNativeReadCode(code) ? code : null;
  const callerCode = nativeCode ? null
    : (timedOut || nativeReply && code === "test.native_rejection_unknown") ? code
      : transport ? "test.native_transport_or_unknown" : "owner_readback.saved_table_read_unbound";
  const correlated = nativeReply || timedOut || transport;
  return { command, dataset, native_code: nativeCode, caller_code: callerCode,
    outcome: nativeReply ? row.outcome : "unknown", stage: correlated ? row.stage : null,
    ...(correlated && /^upgrade-[0-9a-f]{16}$/.test(row.command_id ?? "") && { command_id: row.command_id }) };
}

function savedTableAccessRefusal(status, owner, dataset) {
  const state = status?.state, reason = status?.reason;
  const tokenPresent = typeof status?.lifecycle_token === "string" && status.lifecycle_token.length > 0;
  const valid = status?.schema_version === 1 && Number.isSafeInteger(status.runtime_generation) && status.runtime_generation >= 0
    && Number.isSafeInteger(status.observed_at_unix_ms) && status.observed_at_unix_ms >= 0
    && typeof status.person_id === "string" && typeof status.personal_workspace_id === "string" && (
      state === "available" && reason === null && tokenPresent
      || state === "locked" && reason === `${SAVED_TABLE_ACCESS}_locked` && tokenPresent
      || state === "unknown" && isNativeReadCode(reason) && status.lifecycle_token === null);
  const sameOwner = valid && status.person_id === owner.person_id && status.personal_workspace_id === owner.workspace_id;
  if (sameOwner && state === "available") return null;
  return { command: `${SAVED_TABLE_ACCESS}.status`, dataset, native_code: sameOwner ? reason : null,
    caller_code: !valid ? "owner_readback.saved_table_access_status_invalid"
      : !sameOwner ? "owner_readback.saved_table_access_owner_mismatch" : null,
    outcome: "succeeded", stage: "completed", access_state: sameOwner ? state : null };
}

function savedTableReadError(fact, retryOf, unsettled = false) {
  const code = unsettled ? "owner_readback.saved_table_access_unsettled" : fact.native_code ?? fact.caller_code;
  return Object.assign(new Error(code), { savedTableReadFailure: { ...fact,
    ...(retryOf && { retry_of: retryOf }),
    ...(unsettled && { observation: "unsettled", observation_budget_ms: SAVED_TABLE_WAIT_MS }) } });
}

const savedTableFailureFields = (error) => error?.savedTableReadFailure
  ? { error_code: error.message, native_read_failure: error.savedTableReadFailure }
  : { error_code: safeError(error) };

function savedOwnerTableReader(context, owner, { now, pause }) {
  const expected = context.m00InitializationOwner;
  if (!expected) return (name, command, payload) => context.call(name, command, payload);
  requireFact(expected.person_id === owner.person_id && expected.device_id === owner.device_id
    && expected.personal_workspace_id === owner.workspace_id, "native_owner_identity_mismatch");

  // Recovery, not ordinary table I/O, has one shared deadline per snapshot.
  let accessChecked = false, deadline = null, backoff = 250;
  const record = (fact) => {
    (context.report.saved_owner_table_read_refusals ??= []).push(fact);
    return fact;
  };
  const remaining = (fact, retryOf) => {
    const ms = Math.floor(deadline - now());
    if (ms <= 0) throw savedTableReadError(fact, retryOf, true);
    return ms;
  };
  const statusCommand = `${SAVED_TABLE_ACCESS}.status`;
  const waitForAccess = async (dataset, refusal = null, retryOf = null) => {
    for (;;) {
      let timeoutMs = SAVED_TABLE_OBSERVATION_IPC_MS;
      if (refusal) {
        deadline ??= now() + SAVED_TABLE_WAIT_MS;
        await pause(Math.min(backoff, remaining(refusal, retryOf)));
        backoff = Math.min(backoff * 2, 4000);
        timeoutMs = Math.min(timeoutMs, remaining(refusal, retryOf));
      }
      const originalRow = originalOwnerReadRow(context);
      let status;
      try { status = await context.call("xingshi_external_access_status", statusCommand, {}, { timeoutMs }); }
      catch (error) { throw savedTableReadError(record(savedTableReadRejection(error, originalRow(), statusCommand, dataset)), retryOf); }
      const next = savedTableAccessRefusal(status, owner, dataset);
      if (!next) {
        // A status snapshot is not a lease; the next native read still checks its own admission.
        if (refusal) remaining(refusal, retryOf);
        return;
      }
      refusal = record(next);
      if (next.access_state !== "unknown" || next.native_code !== SAVED_TABLE_ACCESS_UNKNOWN) throw savedTableReadError(next, retryOf);
    }
  };
  return async (name, command, payload) => {
    if (!accessChecked) { await waitForAccess(payload.dataset); accessChecked = true; }
    let refusal = null, retryOf = null;
    for (;;) {
      const options = refusal ? { timeoutMs: Math.min(SAVED_TABLE_OBSERVATION_IPC_MS, remaining(refusal, retryOf)) } : null;
      const originalRow = originalOwnerReadRow(context);
      try { return await (options ? context.call(name, command, payload, options) : context.call(name, command, payload)); }
      catch (error) {
        refusal = record(savedTableReadRejection(error, originalRow(), command, payload.dataset));
        // Both native codes may come from admission or the post-read recheck. Only this read can be repeated.
        if (refusal.outcome !== "rejected" || ![SAVED_TABLE_ACCESS_UNKNOWN, SAVED_TABLE_ACCESS_CHANGED].includes(refusal.native_code)) {
          throw savedTableReadError(refusal, retryOf);
        }
        retryOf ??= refusal;
        await waitForAccess(payload.dataset, refusal, retryOf);
      }
    }
  };
}

async function ownerRecordContent(read, dataset, record) {
  requireFact(typeof record.record_id === "string" && typeof record.modified_at === "string", "saved_table_detail_identity_missing");
  let offset = 0, total = null;
  const chunks = [];
  // UTF-8 boundaries can shorten 32 KiB chunks, leaving one bounded trailing chunk.
  for (let count = 0; count < 9; count++) {
    const result = await read("xingshi_formal_business_get", "xingshi.formal.business.get", {
      dataset, record_id: record.record_id, modified_at: record.modified_at, byte_offset: offset, max_output_bytes: 32_768 });
    requireFact(result.dataset === dataset && result.record_id === record.record_id && result.modified_at === record.modified_at
      && result.byte_offset === offset && typeof result.chunk_text === "string" && Number.isSafeInteger(result.total_bytes)
      && result.total_bytes > 0 && result.total_bytes <= SETTINGS_MAX_DETAIL_BYTES && result.chunk_bytes > 0
      && result.chunk_bytes <= 32_768 && Buffer.byteLength(result.chunk_text, "utf8") === result.chunk_bytes
      && (total === null || total === result.total_bytes), "saved_table_detail_chunk_invalid");
    total = result.total_bytes;
    chunks.push(result.chunk_text);
    offset += result.chunk_bytes;
    requireFact(offset <= total && (result.next_offset === null ? offset === total : result.next_offset === offset && offset < total),
      "saved_table_detail_chunk_invalid");
    if (result.next_offset === null) {
      try { return JSON.parse(chunks.join("")); } catch { throw new Error("owner_readback.saved_table_detail_json_invalid"); }
    }
  }
  throw new Error("owner_readback.saved_table_detail_limit");
}

async function ownerBusinessTable(read, dataset, detail, budget) {
  let offset = 0;
  const records = new Map();
  for (let page = 0; page < SETTINGS_MAX_PAGES; page++) {
    const result = await read("xingshi_formal_business_query", "xingshi.formal.business.query", {
      dataset, query_text: null, limit: SETTINGS_PAGE_SIZE, offset, max_output_bytes: 40_960 });
    requireFact(result.dataset === dataset && result.offset === offset && Array.isArray(result.records)
      && result.records.length <= SETTINGS_PAGE_SIZE && typeof result.truncated === "boolean"
      && (result.page_complete === undefined || result.page_complete === true), "saved_table_page_invalid");
    for (const row of result.records) {
      if (dataset === "restore_row_errors") requireFact(typeof row.table_name === "string"
        && /^[a-f0-9]{64}$/.test(row.target_key_sha256 ?? ""), "saved_table_row_identity_invalid");
      const id = dataset === "restore_row_errors" ? JSON.stringify([row.table_name, row.target_key_sha256]) : row.record_id;
      requireFact(typeof id === "string" && id.length > 0 && !records.has(id), "saved_table_row_identity_invalid");
      // Advisory authorization is not part of the stored row, nor of get's canonical content body.
      const { mutation_capabilities: _advisory, ...listing } = row;
      const entry = { listing, ...(detail ? { content: await ownerRecordContent(read, dataset, row) } : {}) };
      budget.bytes += Buffer.byteLength(JSON.stringify(entry), "utf8");
      requireFact(budget.bytes <= SETTINGS_MAX_BYTES, "saved_owner_snapshot_byte_limit");
      records.set(id, entry);
    }
    if (!result.truncated) {
      requireFact(result.next_offset === null, "saved_table_page_invalid");
      return { dataset, complete_public_listing: true, detail_supported: detail,
        source_preview_only: dataset === "restore_row_errors", records: Object.fromEntries(records) };
    }
    requireFact(result.records.length === SETTINGS_PAGE_SIZE && result.next_offset === offset + SETTINGS_PAGE_SIZE,
      "saved_table_page_invalid");
    offset = result.next_offset;
  }
  throw new Error("owner_readback.saved_table_page_limit");
}

export async function readSavedOwnerConfiguration(context, ports = null, { now = () => performance.now(), pause = sleep } = {}) {
  contextKey(context);
  const owner = await nativeOwnerScope(context);
  ports ??= await productPorts(context);
  const channels = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
  const persona = await ports.front("/api/hub/settings?include_prompt_preview=false"), module01 = await ports.front("/api/module01/settings");
  const sequence = await ports.front("/api/sequence");
  const memes = await ports.front("/api/memes");
  requireFact(persona?.persona && Object.hasOwn(persona, "appearance") && Object.hasOwn(persona, "time")
    && Object.hasOwn(persona, "basic_persona_revision") && module01?.personality_model && settings?.roles
    && Array.isArray(sequence.protocols) && Array.isArray(sequence.catalog?.groups)
    && Array.isArray(sequence.interface_catalog?.interfaces) && Number.isSafeInteger(memes?.revision)
    && Array.isArray(memes.categories) && Array.isArray(memes.tags) && Array.isArray(memes.items) && memes.command_profile,
  "saved_owner_settings_shape_invalid");
  const protocols = sequence.protocols.filter((row) => Number.isInteger(row.metadata?.standard_registration_revision));
  const groups = new Set(protocols.map((row) => row.group_id).filter(Boolean));
  const snapshot = { owner: savedFields(owner, ["person_id", "device_id", "workspace_id"]),
    beichen: { channels: ownerRowMap(channels.channels.map(savedChannel), (row) => row.channel_id),
      roles: clone(settings.roles) },
    persona: savedFields(persona, ["persona", "appearance", "time", "basic_persona_revision"]),
    module01: { ...savedFields(module01, ["schema_version", "revision", "context_limits", "conversation_debug", "soft_budget", "emergency_boundaries"]),
      personality_model: savedFields(module01.personality_model, ["binding", "revision", "user_max_concurrency"]) },
    workbench: workbenchConfiguration(await context.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {})),
    sequence: { registered_protocols: ownerRowMap(protocols, (row) => row.protocol_id),
      registered_groups: ownerRowMap(sequence.catalog.groups.filter((row) => groups.has(row.group_id)), (row) => row.group_id),
      nongenerated_interface_cards: ownerRowMap(sequence.interface_catalog.interfaces.filter((row) => row.source !== "capability_registry"),
        (row) => `${row.kind}:${row.ref_id}`) },
    meme_library: { revision: memes.revision, categories: ownerRowMap(memes.categories.map((row) => savedFields(row, ["id", "name", "enabled"])), (row) => row.id),
      tags: ownerRowMap(memes.tags.map((row) => savedFields(row, ["id", "name", "enabled"])), (row) => row.id),
      items: clone(memes.items), command_profile: clone(memes.command_profile) } };
  const budget = { bytes: Buffer.byteLength(JSON.stringify(snapshot), "utf8") };
  requireFact(budget.bytes <= SETTINGS_MAX_BYTES, "saved_owner_snapshot_byte_limit");
  const readTable = savedOwnerTableReader(context, owner, { now, pause });
  snapshot.tables = {};
  for (const [dataset, detail] of SETTINGS_TABLES) snapshot.tables[dataset] = await ownerBusinessTable(readTable, dataset, detail, budget);
  return snapshot;
}

export async function seedSavedOwnerConfiguration(context, state, ports, nonce) {
  contextKey(context);
  requireFact(state.savedConfigurationPhase === undefined && /^[a-f0-9]{24}$/.test(nonce), "saved_configuration_seed_already_attempted_no_replay");
  state.savedConfigurationPhase = "seed_started";
  try {
    await nativeOwnerScope(context);
    const before = workbenchConfiguration(await context.call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {}));
    const channel = { channel_id: `internal_owner_disabled_${nonce}`, provider_id: "internal_owner_disabled", adapter: "openai",
      channel_role: "chat", system_managed: false, enabled: false, native_web_search_enabled: false,
      base_url: "http://127.0.0.1:9/v1", auth_kind: "bearer", max_concurrent: 3, headers: { "X-Owner-Continuity": nonce },
      models: [{ model_id: `owner_${nonce}`, provider_model: `retained_${nonce}`, operations: ["chat"], capabilities: ["tool_calling"],
        default_parameters: { temperature: 0.17, top_p: 0.73, max_tokens: 317 } }], options: { api_variant: "openai_chat_completions" } };
    requireFact(!Object.hasOwn(before.channels, channel.channel_id), "saved_workbench_fixture_collision");
    const result = await ownerMutation(context, "llm_workbench_provider_management_apply", "llm.management.providers.apply", {
      expected_revision: before.catalog_revision, caller_idempotency_key: `owner-disabled-channel-${nonce}`,
      mutation: { mutation_kind: "put_channel", channel, credential_action: "keep" } });
    requireFact(result.catalog?.disposition === "applied" && result.runtime?.state === "applied"
      && result.catalog.receipt?.channel_id === channel.channel_id && result.catalog.receipt.changed === true
      && result.catalog.receipt.expected_revision === before.catalog_revision
      && result.catalog.receipt.catalog_revision === before.catalog_revision + 1, "saved_workbench_mutation_not_confirmed");
    const acknowledged = workbenchConfiguration(result.catalog.snapshot);
    const emptyCredential = { credential_ref: `credential.workbench.channel.${digest(channel.channel_id).slice(0, 32)}`,
      credential_present: false, masked_tail: null, generation: 0 };
    requireFact(acknowledged.catalog_revision === before.catalog_revision + 1
      && Object.keys(acknowledged.channels).length === Object.keys(before.channels).length + 1
      && isDeepStrictEqual(acknowledged.channels[channel.channel_id], { channel, credential: emptyCredential }), "saved_workbench_fixture_changed");
    for (const [id, original] of Object.entries(before.channels))
      requireFact(isDeepStrictEqual(acknowledged.channels[id], original), "saved_workbench_existing_channel_changed");
    state.savedWorkbenchFixture = { channel_id: channel.channel_id, receipt: clone(result.catalog.receipt), model_task_or_probe_commands_issued: 0,
      disabled: true, credential_supplied: false };
    const memes = await ports.front("/api/memes");
    requireFact(Number.isSafeInteger(memes?.revision) && Array.isArray(memes.categories) && Array.isArray(memes.items)
      && memes.items.length === 0 && !memes.categories.some((row) => row.name === `owner_${nonce}`), "saved_meme_source_not_empty_or_unique");
    const memeIntent = { operation: "category.create", name: `owner_${nonce}`, enabled: true, expected_revision: memes.revision };
    await appendFile(join(context.paths.root, "native-persistent-owner-intents.jsonl"), JSON.stringify({
      kind: "native_owner_intent_not_acknowledgement", command: "beichen.memes.category.create", intent: clone(memeIntent),
      observed_at_utc: new Date().toISOString(),
    }) + "\n");
    const category = await ports.front("/api/memes/mutate", memeIntent);
    requireFact(typeof category?.id === "string" && category.revision === memes.revision + 1, "saved_meme_category_not_confirmed");
    state.savedMemeFixture = { id: category.id, name: memeIntent.name, enabled: true,
      original_default_categories_observed: memes.categories.length, images_imported: 0, source_images: 0 };
    state.savedOwnerConfiguration = await readSavedOwnerConfiguration(context, ports);
    state.savedOwnerConfiguration.meme_fixture = clone(state.savedMemeFixture);
    requireFact(isDeepStrictEqual(state.savedOwnerConfiguration.workbench, acknowledged), "saved_workbench_independent_readback_changed");
    requireFact(isDeepStrictEqual(state.savedOwnerConfiguration.meme_library.categories[category.id],
      savedFields(state.savedMemeFixture, ["id", "name", "enabled"])) && state.savedOwnerConfiguration.meme_library.items.length === 0,
    "saved_meme_category_independent_readback_changed");
    state.savedConfigurationPhase = "seed_completed";
    return state.savedOwnerConfiguration;
  } catch (error) { state.savedConfigurationPhase = "held_no_replay"; throw error; }
}

function observedTimeMicros(timestamp, code) {
  requireFact(typeof timestamp === "string", code);
  const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?(?:Z|[+-]\d{2}:\d{2})$/.exec(timestamp);
  const milliseconds = Date.parse(timestamp);
  requireFact(match && Number.isFinite(milliseconds), code);
  const [year, month, day, hour, minute, second] = match.slice(1, 7).map(Number);
  const calendar = new Date(0);
  calendar.setUTCFullYear(year, month - 1, day); calendar.setUTCHours(hour, minute, second, 0);
  requireFact(year >= 1 && calendar.getUTCFullYear() === year && calendar.getUTCMonth() + 1 === month
    && calendar.getUTCDate() === day && calendar.getUTCHours() === hour && calendar.getUTCMinutes() === minute
    && calendar.getUTCSeconds() === second, code);
  return BigInt(milliseconds) * 1000n + BigInt((match[7] ?? "").padEnd(6, "0").slice(3));
}

export function assertPersonaSettingsPreserved(before, after) {
  const persistent = (value) => {
    requireFact(value && typeof value === "object" && !Array.isArray(value)
      && value.time && typeof value.time === "object" && !Array.isArray(value.time)
      && Object.hasOwn(value.time, "now") && typeof value.time.now === "string", "saved_persona_runtime_time_invalid");
    observedTimeMicros(value.time.now, "saved_persona_runtime_time_invalid");
    const { now: _runtimeObservation, ...time } = value.time;
    return { ...value, time };
  };
  requireFact(isDeepStrictEqual(persistent(before), persistent(after)), "saved_persona_changed");
  return { field: "persona.time.now", before: before.time.now, after: after.time.now,
    role: "validated_runtime_clock_observation_not_persisted_content", compared_as_persisted_content: false,
    all_other_fields_compared_exactly: true };
}

export function assertRelationshipAccountBindingsPreserved(expected, actual) {
  const beforeRows = expected.tables.relationship_account_bindings.records;
  const afterRows = actual.tables.relationship_account_bindings.records;
  const code = "saved_table_original_record_changed";
  requireFact(beforeRows && afterRows && typeof beforeRows === "object" && typeof afterRows === "object"
    && !Array.isArray(beforeRows) && !Array.isArray(afterRows)
    && isDeepStrictEqual(Object.keys(beforeRows).sort(), Object.keys(afterRows).sort()), code);
  const observations = [];
  for (const [id, before] of Object.entries(beforeRows)) {
    const after = afterRows[id];
    if (isDeepStrictEqual(before, after)) continue;
    const old = before?.listing, current = after?.listing;
    requireFact(old?.derived === true && current?.derived === true && old.record_id === id && current.record_id === id
      && old.account_key === id && current.account_key === id
      && ["account_key", "account_value", "person_id", "relationship_record_id", "created_at"].every((key) =>
        typeof old[key] === "string" && old[key].length > 0 && old[key] === current[key]), code);
    const { modified_at: beforeTime, ...beforeListing } = old;
    const { modified_at: afterTime, ...afterListing } = current;
    requireFact(isDeepStrictEqual({ ...before, listing: beforeListing }, { ...after, listing: afterListing }), code);
    const canonicalBefore = expected.tables.relationship_records;
    const canonicalAfter = actual.tables.relationship_records;
    const previous = canonicalBefore?.records?.[old.relationship_record_id];
    const next = canonicalAfter?.records?.[old.relationship_record_id];
    requireFact(canonicalBefore?.complete_public_listing === true && canonicalAfter?.complete_public_listing === true
      && canonicalBefore.detail_supported === true && canonicalAfter.detail_supported === true
      && previous && next && Object.hasOwn(previous, "content") && previous.content !== null
      && previous.listing?.record_id === old.relationship_record_id && previous.listing.person_id === old.person_id
      && isDeepStrictEqual(previous, next), code);
    requireFact(observedTimeMicros(afterTime, code) > observedTimeMicros(beforeTime, code), code);
    observations.push({ dataset: "relationship_account_bindings", record_id: id,
      relationship_record_id: old.relationship_record_id, field: "listing.modified_at", before: beforeTime, after: afterTime,
      role: "same_mapping_derived_index_refresh_not_user_relationship_change",
      canonical_record_compared_exactly: true, all_other_fields_compared_exactly: true });
  }
  return observations;
}

export function assertSavedOwnerConfiguration(expected, actual) {
  const retained = (before, after, code) => {
    for (const [id, row] of Object.entries(before)) requireFact(isDeepStrictEqual(after[id], row), code);
  };
  requireFact(isDeepStrictEqual(actual.owner, expected.owner), "saved_configuration_owner_changed");
  retained(expected.beichen.channels, actual.beichen.channels, "saved_beichen_channel_changed");
  retained(expected.beichen.roles, actual.beichen.roles, "saved_beichen_model_binding_changed");
  const personaRuntimeObservation = assertPersonaSettingsPreserved(expected.persona, actual.persona);
  requireFact(isDeepStrictEqual(actual.module01, expected.module01), "saved_personality_runtime_settings_changed");
  requireFact(actual.workbench.schema_version === expected.workbench.schema_version
    && actual.workbench.catalog_revision >= expected.workbench.catalog_revision, "saved_workbench_revision_regressed");
  retained(expected.workbench.channels, actual.workbench.channels, "saved_workbench_channel_changed");
  for (const key of ["registered_protocols", "registered_groups", "nongenerated_interface_cards"])
    retained(expected.sequence[key], actual.sequence[key], "saved_sequence_definition_changed");
  requireFact(expected.meme_library.items.length === 0 && actual.meme_library.items.length === 0
    && actual.meme_library.revision >= expected.meme_library.revision, "saved_meme_library_not_empty_or_revision_regressed");
  requireFact(isDeepStrictEqual(actual.meme_library.categories[expected.meme_fixture.id],
    savedFields(expected.meme_fixture, ["id", "name", "enabled"])), "saved_meme_custom_category_changed");
  const defaults = Object.values(actual.meme_library.categories).filter((row) => row.id !== expected.meme_fixture.id);
  requireFact(defaults.length === 1 && defaults[0].name === "\u9ed8\u8ba4" && defaults[0].enabled === true,
    "saved_meme_default_category_count_invalid");
  requireFact(isDeepStrictEqual(actual.meme_library.tags, expected.meme_library.tags)
    && isDeepStrictEqual(actual.meme_library.command_profile, expected.meme_library.command_profile), "saved_meme_vocabulary_changed");
  let derivedAccountBindingRefreshes = [];
  for (const [dataset] of SETTINGS_TABLES) {
    requireFact(actual.tables[dataset]?.complete_public_listing === true, "saved_table_listing_incomplete");
    if (dataset === "relationship_account_bindings") derivedAccountBindingRefreshes = assertRelationshipAccountBindingsPreserved(expected, actual);
    else retained(expected.tables[dataset].records, actual.tables[dataset].records, "saved_table_original_record_changed");
  }
  return { persona_runtime_observation: personaRuntimeObservation, derived_account_binding_refreshes: derivedAccountBindingRefreshes };
}

export function savedConfigurationSummary(snapshot, fixture) {
  const interfaces = Object.keys(snapshot.sequence.nongenerated_interface_cards).length;
  return { status: "passed", scope: "normal_owner_public_values_not_raw_sql_or_secret_bytes", snapshot_sha256: digest(snapshot),
    workbench_channels: Object.keys(snapshot.workbench.channels).length, workbench_disabled_fixture: fixture,
    beichen_channels: Object.keys(snapshot.beichen.channels).length, beichen_role_bindings: Object.keys(snapshot.beichen.roles).length,
    persona_complete_public_settings: true, persona_or_sequence_additional_settings_seeded: false,
    sequence_registered_protocols: Object.keys(snapshot.sequence.registered_protocols).length,
    nongenerated_interface_cards: interfaces, user_interface_origin_exposed: false, user_additional_interface_count: interfaces === 0 ? 0 : null,
    meme_empty_library: { images: snapshot.meme_library.items.length, categories: Object.keys(snapshot.meme_library.categories).length,
      default_named_categories: Object.values(snapshot.meme_library.categories).filter((row) => row.name === "\u9ed8\u8ba4").length,
      custom_category: snapshot.meme_fixture ?? null, nonempty_library_upgrade_supported: false },
    tables: Object.fromEntries(Object.entries(snapshot.tables).map(([dataset, table]) => [dataset, {
      rows: Object.keys(table.records).length, empty: Object.keys(table.records).length === 0,
      nonempty_preservation_exercised: Object.keys(table.records).length > 0, complete_public_listing: true,
      detail_supported: table.detail_supported, full_content_records: table.detail_supported ? Object.keys(table.records).length : 0,
      full_content_readback: table.detail_supported && Object.keys(table.records).length > 0, source_preview_only: table.source_preview_only }])),
    comparison_scope: "persistent_user_fields_exact_with_explicit_runtime_and_derived_observations",
    raw_public_api_byte_equality_claimed: false,
    atomic_snapshot: false, raw_secret_bytes_read: false, paid_model_or_network_probe: false,
    limits: ["Canonical public business datasets only; derived aliases and physical SQL/internal audit tables are not equivalent.",
      "Empty datasets prove a zero-row projection only, not nonempty migration.",
      "Persona and sequence values are read-only baselines; interface user origin is not exposed.",
      "Meme evidence is only the approved fresh a07 empty library plus one added category; no general taxonomy or nonempty library migration claim.",
      "Credential references/presence/generation/masked tails are public metadata, not proof of secret-byte equality."] };
}

async function readVoiceFixture(path, limit, expectedBytes = null) {
  const before = await lstat(path, { bigint: true });
  requireFact(before.isFile() && !before.isSymbolicLink() && before.size > 0n && before.size <= BigInt(limit)
    && (expectedBytes === null || before.size === BigInt(expectedBytes))
    && nativePathKey(await realpath(path)) === nativePathKey(path), "voice_test_file_unavailable");
  const file = await open(path, "r");
  try {
    const same = current => ["dev", "ino", "size", "mtimeNs"].every(key => current[key] === before[key]);
    requireFact(same(await file.stat({ bigint: true })), "voice_test_file_changed");
    const bytes = Buffer.alloc(Number(before.size) + 1);
    let used = 0;
    while (used < bytes.length) {
      const { bytesRead } = await file.read(bytes, used, bytes.length - used, used);
      if (bytesRead === 0) break;
      used += bytesRead;
    }
    requireFact(used === Number(before.size) && same(await file.stat({ bigint: true }))
      && same(await lstat(path, { bigint: true })), "voice_test_file_changed");
    return bytes.subarray(0, used);
  } finally { await file.close(); }
}

export async function loadVoiceTestConfig(env = process.env, { requirePair = false } = {}) {
  const path = env[VOICE_TEST_CONFIG_ENV];
  requireFact(path !== undefined && path !== "", "voice_test_config_missing");
  requireFact(typeof path === "string" && isAbsolute(path) && path.toLowerCase().endsWith(".json")
    && !/[\x00-\x1f]/.test(path), "voice_test_config_path_invalid");
  let bytes, data;
  try { bytes = await readVoiceFixture(path, 32 * 1024); }
  catch { throw new Error("owner_readback.voice_test_config_unreadable"); }
  try { data = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)); }
  catch { throw new Error("owner_readback.voice_test_config_invalid"); }
  requireFact(data && Object.keys(data).sort().join(",") === "inputs,reference_text,schema_version"
    && data.schema_version === 1 && typeof data.reference_text === "string" && data.reference_text.trim()
    && Array.isArray(data.inputs) && [1, 3].includes(data.inputs.length), "voice_test_config_invalid");
  const extensions = { gpt: ".ckpt", sovits: ".pth", reference: ".wav" }, slots = new Map();
  for (const row of data.inputs) {
    requireFact(row && Object.keys(row).sort().join(",") === "bytes,name,path,slot"
      && typeof row.slot === "string" && Object.hasOwn(extensions, row.slot) && !slots.has(row.slot)
      && typeof row.path === "string" && isAbsolute(row.path) && !/[\x00-\x1f]/.test(row.path)
      && typeof row.name === "string" && row.name === basename(row.path) && row.name.length <= 255
      && row.name.toLowerCase().endsWith(extensions[row.slot]) && !/[<>:"/\\|?*\x00-\x1f]/.test(row.name)
      && Number.isSafeInteger(row.bytes) && row.bytes > 0 && row.bytes <= (row.slot === "reference" ? 8 * 1024 ** 2 : 1024 ** 3),
    "voice_test_config_invalid");
    slots.set(row.slot, Object.freeze(row));
  }
  requireFact(slots.has("reference"), "voice_test_config_invalid");
  requireFact(!requirePair || slots.size === 3, "voice_test_config_private_pair_required");
  const inputs = Object.keys(extensions).filter(slot => slots.has(slot)).map(slot => slots.get(slot));
  return Object.freeze({ inputs: Object.freeze(inputs), reference: slots.get("reference"), referenceText: data.reference_text });
}

async function approvedSpeechReference(reference) {
  try { return await readVoiceFixture(reference.path, 8 * 1024 ** 2, reference.bytes); }
  catch (error) { throw new Error(error?.message === "owner_readback.voice_test_file_changed"
    ? "owner_readback.cpu_speech_reference_changed" : "owner_readback.cpu_speech_reference_unavailable"); }
}

function speechHealth(catalog) {
  const health = catalog.runtime?.channels?.[CPU_SPEECH_CHANNEL];
  if (!health) return { available: false, reason: "channel_health_not_exposed" };
  const result = { available: true, ...savedFields(health, ["provider_id", "channel_id", "status", "voice", "mode", "inference_running",
    "verified_inference", "last_error", "preflight_error", "effective"]) };
  requireFact(health.status === "ready" && health.verified_inference !== false, "cpu_speech_health_not_ready");
  const effective = health.effective;
  if (effective) requireFact(effective.ok === true && effective.voice === "official-base" && effective.effective_mode === "cpu_fp32"
    && effective.effective_options?.mode === "cpu_fp32" && effective.effective_options.num_threads === 4
    && (effective.torch_num_threads === undefined || effective.torch_num_threads === 4)
    && (effective.torch_version === undefined || typeof effective.torch_version === "string" && effective.torch_version.endsWith("+cpu"))
    && (effective.detected_precision === undefined || effective.detected_precision === "float32")
    && (effective.sessions === undefined || Array.isArray(effective.sessions) && effective.sessions.every((session) =>
      session.cuda_requested === false && Array.isArray(session.providers) && session.providers.includes("CPUExecutionProvider")
      && !session.providers.includes("CUDAExecutionProvider"))), "cpu_speech_effective_not_cpu");
  return result;
}

/** One public PID only. The shared native Owned observer intentionally accepts yichen.exe only. */
export async function observeInstalledCpuWorker(pid, { runFile = runProcessFile } = {}) {
  requireFact(Number.isSafeInteger(pid) && pid > 0, "cpu_speech_worker_pid_invalid");
  let value;
  try {
    const { stdout } = await runFile(systemPowerShell, ["-NoProfile", "-NonInteractive", "-Command", CPU_WORKER_PID_OBSERVER], {
      env: { ...process.env, YICHEN_VERIFY_CPU_WORKER_PID: String(pid) }, windowsHide: true, timeout: 15_000, maxBuffer: 65_536 });
    value = JSON.parse(stdout.replace(/^\uFEFF/, ""));
  } catch { throw new Error("owner_readback.cpu_speech_worker_observation_unknown"); }
  return savedFields(value, ["pid", "executable", "creation_ticks_utc"]);
}

export function installedCpuUpgradePolicy(context, preservation) {
  const saved = preservation?.saved_user_configuration, state = context.ownerState;
  if (!state?.sealedDefaultTemplates && saved?.original_public_values_unchanged === true
    && !Object.hasOwn(saved, "public_values_equal_except_proved_default_availability")) return {};
  const before = context.report?.owner_readback?.before, seals = context.report?.seals;
  requireFact(state?.phase === "readback_completed" && state.savedConfigurationPhase === "seed_completed"
    && isDeepStrictEqual(state.identity, context.identity) && state.savedOwnerConfiguration && state.readbackSavedOwnerConfiguration
    && before?.kind === "internal_release_owner_readback" && before.phase === "before_upgrade"
    && before.status === "passed" && before.auth_mode === "normal" && before.state === "seed_completed"
    && before.saved_user_configuration?.snapshot_sha256 === digest(state.savedOwnerConfiguration),
  "cpu_speech_private_preservation_proof_required");
  for (const side of ["before", "after"]) {
    const defaults = state.sealedDefaultTemplates[side], source = defaults?.source;
    requireFact(defaults?.side === side && /^[a-f0-9]{64}$/.test(source?.sha256 ?? "")
      && /^[a-f0-9]{64}$/.test(source?.build_id ?? "") && /^[a-f0-9]{64}$/.test(source?.manifest_sha256 ?? "")
      && source.build_id === seals?.[side === "before" ? "baseline_build" : "candidate_build"]
      && source.manifest_sha256 === seals?.[side === "before" ? "baseline_manifest_sha256" : "candidate_manifest_sha256"],
    "cpu_speech_double_sealed_defaults_required");
  }
  const baseline = state.savedOwnerConfiguration, readback = state.readbackSavedOwnerConfiguration;
  const availability = normalizeUpgradeDefaultAvailability(baseline, readback, state.sealedDefaultTemplates.before, state.sealedDefaultTemplates.after);
  const comparison = assertSavedOwnerConfiguration(baseline, availability.comparison);
  requireFact(saved?.status === "passed" && saved.user_configuration_preserved === true
    && saved.public_values_equal_except_proved_default_availability === true
    && saved.original_public_values_unchanged === (availability.changes.length === 0)
    && saved.baseline_snapshot_sha256 === digest(baseline) && saved.snapshot_sha256 === digest(readback)
    && isDeepStrictEqual(saved.default_availability_projection_changes, availability.changes)
    && isDeepStrictEqual(preservation.persona_runtime_observation, comparison.persona_runtime_observation)
    && isDeepStrictEqual(preservation.derived_account_binding_refreshes, comparison.derived_account_binding_refreshes),
  "cpu_speech_preservation_comparison_changed");
  requireFact(/^internal_owner_[a-f0-9]{24}$/.test(state.localChannel?.channel_id ?? "")
    && /^http:\/\/127\.0\.0\.1:[0-9]+\/v1$/.test(state.localChannel?.base_url ?? "")
    && isDeepStrictEqual(state.binding, { channel_id: state.localChannel.channel_id, model_id: MODEL }),
  "cpu_speech_owned_primary_proof_required");
  assertUpgradeModelRoles({ roles: readback.beichen.roles }, state.sealedDefaultTemplates.after, state.localChannel,
    state.originalModelRoles, state.sealedDefaultTemplates.before);
  return { cpuDefaultTemplates: state.sealedDefaultTemplates.after, cpuOwnedPrimary: clone(state.localChannel),
    cpuOriginalModelRoles: clone(readback.beichen.roles) };
}

export async function runOptionalInstalledCpuSpeech(context, preservation, {
  env = process.env, ports = null, readReference, now = () => performance.now(), observeWorker = observeInstalledCpuWorker,
} = {}) {
  const option = env[INSTALLED_CPU_SPEECH_ENV];
  if (option === undefined || option === "" || option === "0") return { enabled: false, status: "not_requested" };
  requireFact(option === "1", "cpu_speech_option_invalid");
  contextKey(context);
  requireFact([context.paths.workspace, context.paths.fixtureRoot, context.paths.installation, context.paths.data, context.paths.root]
    .every((path) => /^i:\\/i.test(resolve(path))), "cpu_speech_i_drive_fixture_required");
  requireFact(context.installedCpuSpeechPhase === undefined, "cpu_speech_already_attempted_no_replay");
  requireFact(preservation?.kind === "internal_release_owner_readback" && preservation.phase === "after_upgrade"
    && preservation.status === "passed" && preservation.state === "readback_completed" && preservation.auth_mode === "normal"
    && preservation.same_person_device_and_data_root === true && preservation.conversation?.acknowledged === true,
  "cpu_speech_preservation_first_required");
  const defaultPolicy = installedCpuUpgradePolicy(context, preservation);
  const preservationPath = join(context.paths.root, "owner-readback-after.json");
  const preservationBytes = await readFile(preservationPath);
  requireFact(preservationBytes.toString("utf8") === JSON.stringify(preservation, null, 2) + "\n", "cpu_speech_preservation_receipt_changed");
  context.report.owner_readback ??= {};
  context.report.owner_readback.after = preservation;
  return executeInstalledCpuSpeech(context, { preservation: { status: "passed", receipt_path: preservationPath,
    receipt_sha256: digest(preservationBytes), comparison_precedes_speech_mutations: true } },
  { env, ports, readReference, now, observeWorker, ...defaultPolicy });
}

export async function runFreshInstalledCpuSpeech(context, reference, options = {}) {
  contextKey(context);
  requireFact([context.paths.workspace, context.paths.fixtureRoot, context.paths.installation, context.paths.data, context.paths.root]
    .every((path) => /^i:\\/i.test(resolve(path))), "cpu_speech_i_drive_fixture_required");
  requireFact(context.installedCpuSpeechPhase === undefined && !context.freshCpuPreparation, "cpu_speech_already_attempted_no_replay");
  requireFact(reference && Object.keys(reference).sort().join(",") === "path,sha256"
    && /^[a-f0-9]{64}$/.test(reference.sha256 ?? "") && typeof reference.path === "string"
    && resolve(reference.path).startsWith(resolve(context.paths.workspace, ".validation") + sep), "cpu_speech_fresh_source_invalid");
  const bytes = await readFile(reference.path), fresh = JSON.parse(bytes.toString("utf8"));
  requireFact(digest(bytes) === reference.sha256 && fresh.kind === "internal_release_fresh_acceptance" && fresh.status === "passed"
    && fresh.application_starts === 0 && fresh.old_data_inherited === false
    && nativePathKey(fresh.installed_program) === nativePathKey(context.paths.installation)
    && context.report.registration?.initial_identity_count === 0 && context.report.registration.normal_formal_device === true
    && context.report.counters?.identity_creates === 1 && context.report.counters?.app_starts === 1
    && context.report.first_start_claim?.sha256, "cpu_speech_fresh_registration_required");
  const source = { fresh_installation_source: { ...reference, build_id: fresh.build_id,
    manifest_sha256: fresh.manifest_sha256, installer_sha256: fresh.installer_sha256,
    independent_of_original_upgrade_instance: true } };
  if (options.preparePrimary === true) {
    const owner = await nativeOwnerScope(context);
    requireFact(owner.build_id === fresh.build_id && isDeepStrictEqual(owner.process, context.report.application_process), "cpu_speech_fresh_process_changed");
    context.freshCpuPreparation = true;
    return executeCpuWithLocalPrimary(context, source, options, { fresh: true });
  }
  return executeInstalledCpuSpeech(context, source, { ...options, fresh: true });
}

export async function completeFreshCpuAfterRolePrecondition(context, reference, confirmation, options = {}) {
  contextKey(context);
  requireFact(context.installedCpuSpeechPhase === undefined && /^[a-f0-9]{64}$/.test(reference?.sha256 ?? "")
    && resolve(reference.path).startsWith(resolve(context.paths.workspace, ".validation") + sep), "cpu_settings_completion_source_invalid");
  const bytes = await readFile(reference.path), failed = JSON.parse(bytes.toString("utf8"));
  requireFact(digest(bytes) === reference.sha256 && failed.kind === "installed_fresh_cpu_speech_acceptance" && failed.status === "failed"
    && failed.attempts?.length === 0 && failed.automatic_retries === 0 && failed.prewarm_calls === 0
    && failed.http_failure?.method === "POST" && failed.http_failure.path === "/api/settings"
    && failed.http_failure.http_status === 400 && failed.http_failure.code === "invalid_request" && failed.http_failure.outcome === "rejected"
    && nativePathKey(failed.data_root) === nativePathKey(context.paths.data)
    && isDeepStrictEqual(failed.owner, context.report.registration?.identity)
    && confirmation?.requested_channel_and_other_channel_values_verified === true && confirmation.only_tts_role_changed === true
    && isDeepStrictEqual(confirmation.roles_after, { ...confirmation.roles_before, tts: {
      enabled: true, channel_id: CPU_SPEECH_CHANNEL, model_id: "gpt_sovits_minimal_v2proplus" } }),
  "cpu_settings_completion_known_rejection_required");
  return executeInstalledCpuSpeech(context, { fresh_installation_source: clone(failed.fresh_installation_source),
    corrected_known_configuration_rejection: clone(reference), prepared_configuration: { reference: clone(failed.reference),
      configuration_before_sha256: failed.configuration_before_sha256, configuration_requested_sha256: failed.configuration_requested_sha256,
      confirmation: clone(confirmation) } }, { ...options, fresh: true });
}

export const installedCpuChannelDigest = (channel) => digest(savedChannel(channel));

function managedCpuPrimaryChannel(id, provider) {
  return { channel_id: id, provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat",
    enabled: true, native_web_search_enabled: false, base_url: provider.base_url, auth_kind: "bearer", api_key: provider.token,
    max_concurrent: 1, headers: {}, options: {}, models: [{ model_id: MODEL, provider_model: MODEL,
      operations: ["chat"], capabilities: ["tool_calling"], default_parameters: {} }] };
}

export async function runManagedNotebookCpuSpeech(context, options = {}) {
  managedNotebookGate(context);
  requireFact(context.installedCpuSpeechPhase === undefined && !context.managedCpuPreparation, "cpu_speech_already_attempted_no_replay");
  const path = join(context.paths.root, "managed-notebook-after.json"), bytes = await readFile(path), after = JSON.parse(bytes);
  requireFact(after.kind === "internal_release_managed_notebook_readback" && after.phase === "after_upgrade" && after.status === "passed"
    && after.same_new_identity === true && after.new_auth_epoch === true && after.original_operation_queried_not_replayed === true
    && isDeepStrictEqual(after, context.report.managed_notebook?.after) && after.target_build_id === context.report.seals.candidate_build,
  "managed_notebook_cpu_source_required");
  const owner = await nativeOwnerScope(context);
  requireFact(owner.build_id === after.target_build_id && isDeepStrictEqual(owner, after.normal_identity)
    && isDeepStrictEqual(owner.process, context.report.updated_process), "managed_notebook_cpu_owner_changed");
  context.managedCpuPreparation = true;
  return executeCpuWithLocalPrimary(context, { managed_notebook_source: { path, sha256: digest(bytes),
    source_build_id: after.source_build_id, target_build_id: after.target_build_id } }, options);
}

export async function executeCpuWithLocalPrimary(context, source, options, { fresh = false } = {}) {
  const label = fresh ? "fresh" : "managed";
  requireFact(options.allowDefaultTemplates !== true || fresh === true, "cpu_default_templates_only_fresh");
  const voiceConfig = await loadVoiceTestConfig(options.env);
  const defaults = options.allowDefaultTemplates === true
    ? await (options.readDefaultTemplates ?? readInstalledCpuDefaultTemplates)(context, source.fresh_installation_source) : null;
  const model = { failed: false, calls: 0, response() { this.calls++; throw new Error("owner_readback.managed_cpu_chat_forbidden"); } };
  const provider = await startProvider(model), id = `internal_${label}_cpu_${randomBytes(12).toString("hex")}`;
  const preparation = context.report[`${label}_cpu_primary`] = { status: "started", channel_id: id, base_url: provider.base_url,
    model_id: MODEL, private_key_read: false, provider_is_new_and_verifier_owned: true, maximum_concurrency: 1, model_requests: 0 };
  const intents = join(context.paths.root, `${label}-cpu-primary-intents.jsonl`);
  try {
    await writeFile(intents, "", { flag: "wx" });
    const ports = options.ports ?? await productPorts(context, { cpuSpeech: true, managedPrimary: { id, provider } });
    const beforeCatalog = await ports.front("/api/llm/channels"), beforeSettings = await ports.front("/api/settings");
    preparation.catalog_guard = defaults ? assertCpuDefaultTemplateCatalog(beforeCatalog, defaults) : assertOnlyLocalChannel(beforeCatalog);
    if (defaults) preparation.default_catalog_source = defaults.source;
    requireFact(beforeSettings.roles?.primary_chat === null, "managed_cpu_primary_precondition_changed");
    await appendFile(intents, JSON.stringify({ operation: "llm.channel.upsert", channel_id: id, stage: "dispatch_attempted_not_acknowledged" }) + "\n");
    await ports.front("/api/llm/channels", managedCpuPrimaryChannel(id, provider));
    const primary = { enabled: true, channel_id: id, model_id: MODEL };
    await appendFile(intents, JSON.stringify({ operation: "model.role.primary_chat.update", roles: { primary_chat: primary }, stage: "dispatch_attempted_not_acknowledged" }) + "\n");
    await ports.front("/api/settings", { roles: { primary_chat: primary } });
    const saved = await ports.front("/api/settings");
    requireFact(isDeepStrictEqual(saved.roles, { ...beforeSettings.roles, primary_chat: primary }), "managed_cpu_primary_changed_other_roles");
    const savedCatalog = await ports.front("/api/llm/channels");
    const expected = { channel_id: id, base_url: provider.base_url };
    if (defaults) assertCpuDefaultTemplateCatalog(savedCatalog, defaults, expected); else assertOnlyLocalChannel(savedCatalog, expected);
    requireFact(savedCatalog.channels.length === beforeCatalog.channels.length + 1
      && isDeepStrictEqual(ownerRowMap(savedCatalog.channels.filter((channel) => channel.channel_id !== id).map(savedChannel), (channel) => channel.channel_id),
        ownerRowMap(beforeCatalog.channels.map(savedChannel), (channel) => channel.channel_id)), "managed_cpu_primary_changed_other_channels");
    Object.assign(preparation, { status: "passed", roles_before: beforeSettings.roles, roles_after: saved.roles,
      separate_primary_save_before_tts: true });
    const result = await executeInstalledCpuSpeech(context, source, { ...options, ports, fresh, primaryPrepared: true,
      cpuDefaultTemplates: defaults, cpuOwnedPrimary: expected }, voiceConfig);
    requireFact(model.calls === 0 && !model.failed, "managed_cpu_chat_forbidden");
    return result;
  } finally {
    await provider.close();
    Object.assign(preparation, { provider_closed: true, model_requests: model.calls, provider_failed: model.failed });
    await writeFile(join(context.paths.root, `${label}-cpu-primary.json`), JSON.stringify(preparation, null, 2) + "\n", { flag: "wx" });
    requireFact(model.calls === 0 && !model.failed, "managed_cpu_chat_forbidden");
  }
}

async function executeInstalledCpuSpeech(context, source, {
  env = process.env, ports = null, readReference, now = () => performance.now(), observeWorker = observeInstalledCpuWorker,
  fresh = false, primaryPrepared = false,
  cpuDefaultTemplates = null, cpuOwnedPrimary = null, cpuOriginalModelRoles = null,
} = {}, loadedVoiceConfig = null) {
  const { prepared_configuration: prepared, ...sourceEvidence } = source;
  // A prepared completion uses the already admitted reference receipt, not a second private read.
  const voiceConfig = prepared ? null : loadedVoiceConfig ?? await loadVoiceTestConfig(env);
  const managed = source.managed_notebook_source != null;
  requireFact(context.installedCpuSpeechPhase === undefined, "cpu_speech_already_attempted_no_replay");
  context.installedCpuSpeechPhase = "started";
  const intents = join(context.paths.root, "owner-installed-cpu-speech-intents.jsonl");
  const receiptPath = join(context.paths.root, "owner-installed-cpu-speech.json");
  const receipt = { kind: managed ? "installed_managed_notebook_cpu_speech_acceptance" : fresh ? "installed_fresh_cpu_speech_acceptance" : "installed_owner_cpu_speech_acceptance", schema_version: 1, enabled: true, status: "started",
    evidence_class: "REAL_INSTALLED_AUTHENTICATED_OWNER_CPU_SPEECH", started_at_utc: new Date().toISOString(),
    ...sourceEvidence,
    data_root: context.paths.data, channel_id: CPU_SPEECH_CHANNEL, voice: "official-base", mode: "cpu_fp32", num_threads: 4,
    timing_boundaries: { native_frontend_http_timeout_ms: 120000, speech_service_default_timeout_ms: 45000,
      speech_service_timeout_source: "product_source_default_not_publicly_queryable", actual_instance_timeout_observed: false },
    intents_artifact: intents, attempts: [], automatic_retries: 0, prewarm_calls: 0,
    automatic_retries_scope: "verification_http_dispatch_only", product_internal_retry_policy_observed: false,
    external_model_calls: 0, gpu_downloads: 0, paid_provider_calls: 0,
    limits: [managed ? "CPU on the new managed-source notebook identity only, after its exact committed notebook/operation readback; no original-owner relogin or model conversation claim."
      : fresh ? "Independent first-start fresh fixture CPU only; not CPU on the original upgraded identity or Data."
      : "Speech runs only after the independent upgrade preservation and conversation readback have passed.",
      "Only explicitly recorded I-drive fixture speech configuration is used after the source gate.",
      "PCM nonzero samples are execution evidence, not listening quality or speaker-similarity acceptance.",
      "The HTTP timeout is not the product speech-service inference budget.",
      "The PID/image observation proves only the correlated interpreter path, not all loaded weights or native DLL paths."] };
  const record = async (operation, details) => appendFile(intents, JSON.stringify({
    operation, observed_at_utc: new Date().toISOString(), stage: "dispatch_attempted_not_acknowledged", ...details,
  }) + "\n");
  try {
    await writeFile(intents, "", { flag: "wx" });
    const owner = await nativeOwnerScope(context);
    receipt.owner = savedFields(owner, ["person_id", "device_id", "workspace_id"]);
    if (fresh) requireFact(owner.build_id === source.fresh_installation_source.build_id
      && isDeepStrictEqual(owner.process, context.report.application_process), "cpu_speech_fresh_process_changed");
    if (managed) requireFact(owner.build_id === source.managed_notebook_source.target_build_id
      && isDeepStrictEqual(owner.process, context.report.updated_process), "managed_cpu_process_changed");
    if (cpuDefaultTemplates && !fresh) requireFact(owner.build_id === cpuDefaultTemplates.source?.build_id
      && isDeepStrictEqual(owner.process, context.report.updated_process), "cpu_speech_upgrade_process_changed");
    ports ??= await productPorts(context, { cpuSpeech: true });
    const catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
    let binding;
    if (prepared) {
      const cpu = catalog.channels?.filter((channel) => channel.channel_id === CPU_SPEECH_CHANNEL);
      const primary = settings.roles?.primary_chat, enabled = catalog.channels?.filter((channel) => channel.enabled);
      requireFact(cpu?.length === 1 && digest(savedChannel(cpu[0])) === prepared.configuration_requested_sha256
        && isDeepStrictEqual(settings.roles, prepared.confirmation.roles_after)
        && enabled?.length === 2 && enabled.some((channel) => channel.channel_id === CPU_SPEECH_CHANNEL)
        && enabled.some((channel) => channel.channel_id === primary?.channel_id && channel.adapter === "openai"
          && /^internal_cpu_settings_[a-f0-9]{24}$/.test(channel.channel_id)
          && /^http:\/\/127\.0\.0\.1:[0-9]+\/v1$/.test(channel.base_url)), "cpu_settings_completion_prepared_state_changed");
      receipt.reference = clone(prepared.reference);
      receipt.configuration_before_sha256 = prepared.configuration_before_sha256;
      receipt.configuration_requested_sha256 = prepared.configuration_requested_sha256;
      receipt.configuration_readback = clone(prepared.confirmation);
      binding = settings.roles.tts;
    } else {
    const primary = settings.roles?.primary_chat;
    const primaryChannel = catalog.channels?.find((channel) => channel.channel_id === primary?.channel_id);
    if (fresh && !primaryPrepared) assertOnlyLocalChannel(catalog);
    else {
      requireFact(primary?.model_id === MODEL && primaryChannel, "cpu_speech_original_primary_missing");
      const expected = cpuOwnedPrimary ?? { channel_id: primary.channel_id, base_url: primaryChannel.base_url };
      if (cpuDefaultTemplates) {
        requireFact(cpuOwnedPrimary && primary.channel_id === cpuOwnedPrimary.channel_id
          && primaryChannel.base_url === cpuOwnedPrimary.base_url, "cpu_speech_owned_primary_changed");
        if (fresh) assertCpuDefaultTemplateCatalog(catalog, cpuDefaultTemplates, expected);
        else {
          assertUpgradeDefaultTemplateCatalog(catalog, cpuDefaultTemplates, expected);
          assertUpgradeModelRoles(settings, cpuDefaultTemplates, expected, cpuOriginalModelRoles);
        }
      } else assertOnlyLocalChannel(catalog, expected);
    }
    const original = catalog.channels.filter((channel) => channel.channel_id === CPU_SPEECH_CHANNEL);
    requireFact(original.length === 1 && original[0].adapter === "gpt_sovits_minimal" && original[0].channel_role === "tts"
      && Array.isArray(original[0].models), "cpu_speech_existing_channel_required");
    const models = original[0].models.filter((model) => model.operations?.includes("text_to_speech"));
    requireFact(models.length === 1, "cpu_speech_model_ambiguous");
    const bytes = readReference === undefined ? await approvedSpeechReference(voiceConfig.reference) : await readReference();
    requireFact(Buffer.isBuffer(bytes) && bytes.length === voiceConfig.reference.bytes, "cpu_speech_reference_unavailable");
    receipt.reference = { source_path: voiceConfig.reference.path, size_bytes: bytes.length, content_sha256: digest(bytes),
      text: voiceConfig.referenceText, language: "zh" };
    await record("sovits.reference.import", { voice_id: "official-base", size_bytes: bytes.length, content_sha256: receipt.reference.content_sha256 });
    const imported = await ports.front("/api/llm/sovits/references/import", {
      voice_id: "official-base", file_name: voiceConfig.reference.name, content_base64: bytes.toString("base64") });
    requireFact(imported?.voice_id === "official-base" && /^references\/reference-[a-f0-9]{32}\.wav$/.test(imported.audio ?? "")
      && imported.size_bytes === bytes.length && imported.content_sha256 === receipt.reference.content_sha256, "cpu_speech_reference_readback_changed");
    receipt.reference.imported = clone(imported);
    const submitted = { ...savedChannel(original[0]), original_channel_id: CPU_SPEECH_CHANNEL, api_key: "", enabled: true,
      options: { ...clone(original[0].options ?? {}), voice: "official-base", mode: "cpu_fp32", num_threads: 4,
        references: { ...clone(original[0].options?.references ?? {}), "official-base": {
          ...clone(original[0].options?.references?.["official-base"] ?? {}), audio: imported.audio, text: voiceConfig.referenceText, language: "zh" } } } };
    receipt.configuration_before_sha256 = digest(savedChannel(original[0]));
    receipt.configuration_requested_sha256 = digest(savedChannel(submitted));
    await record("llm.channel.upsert", { channel_id: CPU_SPEECH_CHANNEL, requested_sha256: receipt.configuration_requested_sha256 });
    await ports.front("/api/llm/channels", submitted);
    const confirmed = await ports.front("/api/llm/channels");
    const expectedChannels = ownerRowMap(catalog.channels.map(savedChannel), (channel) => channel.channel_id);
    expectedChannels[CPU_SPEECH_CHANNEL] = savedChannel(submitted);
    requireFact(isDeepStrictEqual(ownerRowMap(confirmed.channels.map(savedChannel), (channel) => channel.channel_id), expectedChannels),
      "cpu_speech_channel_upsert_changed_other_fields");
    binding = { enabled: true, channel_id: CPU_SPEECH_CHANNEL, model_id: models[0].model_id };
    await record("model.role.tts.update", { roles: { tts: binding } });
    await ports.front("/api/settings", { roles: { tts: binding } });
    const confirmedSettings = await ports.front("/api/settings");
    requireFact(isDeepStrictEqual(confirmedSettings.roles, { ...settings.roles, tts: binding }), "cpu_speech_other_role_changed");
    receipt.configuration_readback = { requested_channel_and_other_channel_values_verified: true, only_tts_role_changed: true,
      roles_before: clone(settings.roles), roles_after: clone(confirmedSettings.roles) };
    }
    const attachments = new Set();
    for (const [index, text] of CPU_SPEECH_TEXTS.entries()) {
      const attempt = { index: index + 1, text, status: "dispatch_attempted" };
      receipt.attempts.push(attempt);
      await record("speech.synthesize", { index: attempt.index, text, channel_id: CPU_SPEECH_CHANNEL, model_id: binding.model_id });
      const started = now();
      let generated;
      try { generated = await ports.front("/api/test/speech/synthesize", { text }); }
      finally { attempt.synthesis_elapsed_ms = now() - started; }
      validateSpeechAttachment(generated);
      requireFact(!attachments.has(generated.attachment_id), "cpu_speech_attachment_repeated");
      attachments.add(generated.attachment_id);
      attempt.attachment = clone(generated);
      const downloadStarted = now();
      let audio;
      try { audio = await ports.download(generated); }
      finally { attempt.download_elapsed_ms = now() - downloadStarted; }
      requireFact(audio.length === generated.size_bytes, "cpu_speech_download_size_invalid");
      attempt.audio_sha256 = digest(audio);
      attempt.pcm = installedSpeechWaveMetrics(audio);
      attempt.audio_artifact = join(context.paths.root, `owner-installed-cpu-speech-${attempt.index}.wav`);
      await writeFile(attempt.audio_artifact, audio, { flag: "wx" });
      attempt.health = speechHealth(await ports.front("/api/llm/channels"));
      attempt.status = "passed";
    }
    const first = receipt.attempts[0].health.effective, second = receipt.attempts[1].health.effective;
    const reuseExposed = [first, second].every((effective) => effective && Number.isSafeInteger(effective.worker_pid)
      && effective.worker_pid > 0 && Number.isSafeInteger(effective.engine_loads) && Number.isSafeInteger(effective.request_index)
      && typeof effective.engine_reused === "boolean");
    if (managed || fresh && primaryPrepared) requireFact(reuseExposed, "managed_cpu_worker_reuse_not_exposed");
    if (reuseExposed) requireFact(first.worker_pid === second.worker_pid && first.engine_loads === 1 && second.engine_loads === 1
      && first.request_index === 1 && second.request_index === 2 && first.engine_reused === false && second.engine_reused === true,
    "cpu_speech_worker_reuse_not_verified");
    receipt.worker_reuse = reuseExposed ? { status: "verified", worker_pid: first.worker_pid, engine_loads: 1, requests: [1, 2] }
      : { status: "not_exposed", verified: false };
    receipt.cpu_health_receipts_verified = receipt.attempts.every((attempt) => Boolean(attempt.health.effective));
    const publicPids = [first?.worker_pid, second?.worker_pid];
    const positivePid = (pid) => Number.isSafeInteger(pid) && pid > 0;
    const worker = receipt.worker_process = { status: "started", observation_attempts: 0,
      source: "public_effective_worker_pid_then_single_readonly_pid_image_and_creation_time",
      expected_executable: join(dirname(owner.process.executable), CPU_SPEECH_PYTHON),
      public_worker_pids: publicPids.map((pid) => positivePid(pid) ? pid : null) };
    try {
      requireFact(publicPids.every(positivePid), "cpu_speech_worker_pid_not_exposed");
      requireFact(publicPids[0] === publicPids[1], "cpu_speech_worker_pid_changed");
      worker.observation_attempts = 1;
      let observed;
      try { observed = await observeWorker(publicPids[1]); }
      catch { throw new Error("owner_readback.cpu_speech_worker_observation_unknown"); }
      requireFact(observed && !Array.isArray(observed) && positivePid(observed.pid)
        && typeof observed.executable === "string" && isAbsolute(observed.executable)
        && typeof observed.creation_ticks_utc === "string" && /^[0-9]+$/.test(observed.creation_ticks_utc),
      "cpu_speech_worker_observation_invalid");
      worker.observed = savedFields(observed, ["pid", "executable", "creation_ticks_utc"]);
      requireFact(observed.pid === publicPids[1], "cpu_speech_worker_pid_mismatch");
      requireFact(nativePathKey(observed.executable) === nativePathKey(worker.expected_executable), "cpu_speech_worker_not_packaged_python");
      worker.status = "verified_installed_interpreter";
    } catch (error) { worker.status = "failed"; worker.error_code = safeError(error); throw error; }
    receipt.status = "passed";
    context.installedCpuSpeechPhase = "completed";
  } catch (error) {
    receipt.status = "failed"; receipt.error_code = safeError(error); receipt.http_failure = error.httpObservation ?? null;
    context.installedCpuSpeechPhase = "held_no_replay";
  }
  receipt.completed_at_utc = new Date().toISOString();
  context.report.installed_cpu_speech = { ...receipt, receipt_artifact: receiptPath };
  await writeFile(receiptPath, JSON.stringify(receipt, null, 2) + "\n", { flag: "wx" });
  if (receipt.status !== "passed") throw new Error("owner_readback.cpu_speech_failed_no_replay");
  return context.report.installed_cpu_speech;
}

function existingSharedSovitsRoute(catalog, settings, voice) {
  const channels = catalog?.channels;
  requireFact(Array.isArray(channels) && new Set(channels.map((channel) => channel.channel_id)).size === channels.length,
    "shared_sovits_channel_catalog_invalid");
  const channel = channels.find((row) => row.channel_id === CPU_SPEECH_CHANNEL);
  const speech = Array.isArray(channel?.models) ? channel.models.filter((row) => row.operations?.includes("text_to_speech")) : [];
  const tts = settings?.roles?.tts;
  requireFact(channel?.adapter === "gpt_sovits_minimal" && channel.channel_role === "tts" && channel.enabled === true
    && channel.auth_kind === "none" && channel.api_key_present === false && channel.credential_ref_present === false
    && speech.length === 1 && tts?.enabled === true && tts.channel_id === CPU_SPEECH_CHANNEL && tts.model_id === speech[0].model_id
    && (channel.options?.voice ?? "official-base") === voice && (channel.options?.num_threads ?? 4) === 4
    && Array.isArray(channel.local_voice_catalog) && channel.local_voice_catalog.some((row) => row.voice_id === voice),
  "shared_sovits_existing_local_route_required");
  return channel;
}

/** Separate v2 acceptance: call after the prepared environment is promoted by a normal owned restart. */
export async function runInstalledSharedSovitsSpeech(context, source, { observeWorker = observeInstalledSharedSovitsWorker } = {}) {
  contextKey(context);
  requireFact(context.peer?.exitRequested === false && /^i:\\/i.test(resolve(context.paths.workspace))
    && /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/.test(source?.voice_id ?? "") && !context.installedSharedSovitsPhase,
  "shared_sovits_original_scope_required");
  for (let path = resolve(context.paths.root);; path = dirname(path)) {
    const info = await lstat(path);
    requireFact(info.isDirectory() && !info.isSymbolicLink() && nativePathKey(await realpath(path)) === nativePathKey(path),
      "shared_sovits_evidence_root_invalid");
    if (path === resolve(context.paths.workspace)) break;
  }
  context.installedSharedSovitsPhase = "started";
  const output = join(context.paths.root, "owner-installed-shared-sovits.json");
  const intents = join(context.paths.root, "owner-installed-shared-sovits-intents.jsonl");
  const result = { schema_version: 1, kind: "installed_shared_sovits_speech_acceptance", status: "started",
    voice_id: source.voice_id, automatic_retries: 0, prewarm_calls: 0, external_model_calls: 0,
    voice_imports: 0, attempts: [], intent_artifact: intents, receipt_artifact: output,
    scope: "Real authenticated installed speech on the already prepared shared-gpu environment. Auxiliary G2PW runs on CPU in all modes; inference precision and CUDA execution use the native worker's own verified receipt. WAV metrics do not assess listening quality." };
  const intent = (operation, details) => appendFile(intents, JSON.stringify({ operation, stage: "dispatch_attempted_not_acknowledged",
    observed_at_utc: new Date().toISOString(), ...details }) + "\n");
  // A create-only claim prevents a restarted observer from replaying an unknown request.
  try { await writeFile(intents, "", { flag: "wx" }); }
  catch (error) {
    if (error.code === "EEXIST") throw new Error("owner_readback.shared_sovits_already_attempted_no_replay");
    throw error;
  }
  try {
    const owner = await nativeOwnerScope(context);
    requireFact(owner.build_id === source.build_id && owner.person_id === source.person_id && owner.device_id === source.device_id
      && owner.workspace_id === source.workspace_id && isDeepStrictEqual(owner.process, source.process), "shared_sovits_owner_process_changed");
    result.owner = owner;
    result.environment = await readInstalledSharedSovitsBinding(context.paths, owner.process, source);
    const ports = await sharedSpeechPorts(context);
    let catalog = await ports.catalog();
    const settings = await ports.settings(), roles = clone(settings.roles);
    const original = existingSharedSovitsRoute(catalog, settings, source.voice_id);
    const health = catalog.runtime?.channels?.[CPU_SPEECH_CHANNEL];
    requireFact(!health?.inference_running && health?.effective == null, "shared_sovits_prior_inference_or_busy");
    result.original_mode = original.options?.mode ?? "cpu_fp32";
    const expectedChannels = ownerRowMap(catalog.channels.map(savedChannel), (row) => row.channel_id);
    await intent("sovits.dependencies.check", { build_id: source.build_id, lock_sha256: source.lock_sha256 });
    const check = await ports.check();
    requireFact(check?.schema_version === 1 && check.available === true && check.code === null && isDeepStrictEqual(check.missing, [])
      && Array.isArray(check.modes) && isDeepStrictEqual([...check.modes].sort(), [...SHARED_SOVITS_MODES].sort()),
    "shared_sovits_startup_probe_not_ready");
    result.dependency_check = check;
    const attachments = new Set(), seenWorkers = new Set();
    let cpuWorker;
    for (const mode of SHARED_SOVITS_MODES) {
      catalog = await ports.catalog();
      let confirmed = await ports.settings();
      const route = existingSharedSovitsRoute(catalog, confirmed, source.voice_id);
      requireFact(isDeepStrictEqual(confirmed.roles, roles) && !catalog.runtime?.channels?.[CPU_SPEECH_CHANNEL]?.inference_running
        && isDeepStrictEqual(ownerRowMap(catalog.channels.map(savedChannel), (row) => row.channel_id), expectedChannels),
        "shared_sovits_other_channel_changed");
      if ((route.options?.mode ?? "cpu_fp32") !== mode) {
        const body = { ...savedChannel(route), original_channel_id: CPU_SPEECH_CHANNEL, api_key: "",
          options: { ...clone(route.options), mode } };
        await intent("llm.channel.upsert", { channel_id: CPU_SPEECH_CHANNEL, mode });
        await ports.configure(body);
        expectedChannels[CPU_SPEECH_CHANNEL] = savedChannel(body);
        catalog = await ports.catalog();
        confirmed = await ports.settings();
      }
      const selected = existingSharedSovitsRoute(catalog, confirmed, source.voice_id);
      requireFact((selected.options?.mode ?? "cpu_fp32") === mode && isDeepStrictEqual(confirmed.roles, roles)
        && isDeepStrictEqual(ownerRowMap(catalog.channels.map(savedChannel), (row) => row.channel_id), expectedChannels),
      "shared_sovits_configuration_changed");
      const texts = mode === "cpu_fp32" ? CPU_SPEECH_TEXTS : [CPU_SPEECH_TEXTS[mode === "gpu_fp32" ? 0 : 1]];
      for (const [offset, text] of texts.entries()) {
        const attempt = { mode, request_index: offset + 1, status: "dispatch_attempted" };
        result.attempts.push(attempt);
        await intent("speech.synthesize", { mode, request_index: attempt.request_index, channel_id: CPU_SPEECH_CHANNEL });
        const started = performance.now();
        let generated;
        try { generated = await ports.synthesize(text); }
        finally { attempt.synthesis_elapsed_ms = Math.round(performance.now() - started); }
        validateSpeechAttachment(generated);
        requireFact(!attachments.has(generated.attachment_id), "shared_sovits_attachment_repeated");
        attachments.add(generated.attachment_id);
        const audio = await ports.download(generated);
        requireFact(audio.length === generated.size_bytes, "shared_sovits_attachment_size_changed");
        attempt.pcm = installedSpeechWaveMetrics(audio);
        attempt.audio_sha256 = digest(audio);
        attempt.audio_artifact = join(context.paths.root, `owner-installed-shared-sovits-${mode}-${attempt.request_index}.wav`);
        await writeFile(attempt.audio_artifact, audio, { flag: "wx" });
        const current = await ports.catalog();
        attempt.effective = validateSharedSovitsEffective(current.runtime?.channels?.[CPU_SPEECH_CHANNEL],
          result.environment, source.voice_id, mode, attempt.request_index);
        const pid = attempt.effective.worker_pid;
        attempt.worker = validateSharedSovitsWorker(await observeWorker(pid), pid, owner.process, result.environment, mode);
        const key = `${pid}:${attempt.worker.creation_ticks_utc}`;
        if (offset > 0) requireFact(key === cpuWorker, "shared_sovits_cpu_worker_not_reused");
        else {
          requireFact(!seenWorkers.has(key), "shared_sovits_mode_worker_not_replaced");
          seenWorkers.add(key);
          if (mode === "cpu_fp32") cpuWorker = key;
        }
        requireFact(isDeepStrictEqual(ownerRowMap(current.channels.map(savedChannel), (row) => row.channel_id), expectedChannels),
          "shared_sovits_other_channel_changed");
        attempt.status = "passed";
      }
    }
    requireFact(isDeepStrictEqual(await nativeOwnerScope(context), owner) && isDeepStrictEqual((await ports.settings()).roles, roles),
      "shared_sovits_owner_process_changed");
    result.status = "passed";
    result.final_mode = "gpu_fp16";
    context.installedSharedSovitsPhase = "completed";
  } catch (error) {
    result.status = "failed_no_replay";
    result.error_code = safeError(error);
    result.http_failure = error.httpObservation ?? null;
    context.installedSharedSovitsPhase = "held_no_replay";
  }
  result.completed_at_utc = new Date().toISOString();
  context.report.installed_shared_sovits_speech = result;
  await writeFile(output, JSON.stringify(result, null, 2) + "\n", { flag: "wx" });
  if (result.status !== "passed") throw new Error("owner_readback.shared_sovits_failed_no_replay");
  return result;
}

async function completeSeed(context, state, ports, channelGuard) {
  const { model } = state;
  state.conversation = await conversation(ports, model, "seed", context.identity, context);
  return completeSeedAfterConversation(context, state, ports, channelGuard);
}

async function completeSeedAfterConversation(context, state, ports, channelGuard) {
  const { model } = state, sample = model.sample;
  state.memory = await sourceRecord(ports, sample.source_query, true);
  model.ownerResponses.seed.native_source_projection = clone(state.memory);
  model.sourceId = state.memory.record_id;
  const catalog = await ports.front("/api/sequence");
  state.catalog = registeredCatalog(catalog, sample);
  model.ownerResponses.seed.native_registered_definition = catalog.protocols.find((item) => item.protocol_id === sample.definition.protocol_id);
  state.inventory = await candidateInventory(candidateRoot(context, model.evidence.seed.candidate_id));
  const nativeOwners = await seedNativePersistentOwners(context);
  return persistSeedAfterNativeOwners(context, state, nativeOwners, channelGuard);
}

async function persistSeedAfterNativeOwners(context, state, nativeOwners, channelGuard) {
  const { model } = state;
  state.nativeOwners = nativeOwners.state;
  if (state.savedConfigurationPhase === undefined)
    await seedSavedOwnerConfiguration(context, state, await productPorts(context), model.sample.marker.slice(-24));
  requireFact(state.savedConfigurationPhase === "seed_completed", "saved_configuration_original_seed_required");
  model.ownerResponses.seed.saved_user_configuration = clone(state.savedOwnerConfiguration);
  const nativeArtifact = await nativeOwnerArtifact(context, "before", nativeOwners.evidence);
  state.phase = "seed_completed";
  const artifact = await ownerArtifact(context, "before", model.ownerResponses.seed);
  return await persist(context, "before", { kind: "internal_release_owner_readback", version: 1,
    phase: "before_upgrade", status: "passed", schema_version: 1, evidence_class: EVIDENCE_CLASS, state: state.phase,
    scope: "same_product_bytes_manifest_probe_with_nonempty_original_owner_data", owner_response_artifact: artifact,
    auth_mode: "normal", same_data_root_required: true, ...model.evidence.seed,
    model_channel_guard: channelGuard,
    workbench_readiness: state.workbenchReadiness ?? null,
    saved_user_configuration: savedConfigurationSummary(state.savedOwnerConfiguration, state.savedWorkbenchFixture),
    ...(state.continuation ? { continuation: state.continuation } : {}),
    memory: { record_id: state.memory.record_id, projection_sha256: digest(state.memory), exact_query_matches: 1 },
    registered_catalog: state.catalog, candidate_files: state.inventory, conversation: state.conversation,
    native_persistent_owners: nativeOwnerSummary(nativeOwners.evidence), native_owner_response_artifact: nativeArtifact,
    native_owner_intents_artifact: join(context.paths.root, "native-persistent-owner-intents.jsonl"),
    limits: ["synthetic_model_not_real_provider_quality", "read_only_tool_composition_not_arbitrary_skill_or_mcp",
      "same_contract_program_update_not_cross_schema_or_cross_machine_recovery"], provider_closed: false });
}

export async function beforeUpgrade(context) {
  const key = contextKey(context);
  requireFact(!instances.has(key), "seed_attempt_already_exists");
  const sample = specimen(randomBytes(12).toString("hex"));
  const model = new OwnerModel(sample); const provider = await startProvider(model);
  const state = { model, provider, identity: clone(context.identity), phase: "seed_started" };
  instances.set(key, state); context.ownerState = state;
  try {
    const initialization = context.m00InitializationOwner ? await observeUpgradeOwnerInitialization(context, "before_upgrade") : null;
    const ports = await productPorts(context, { observedFrontend: initialization?.frontend });
    state.sealedDefaultTemplates = { before: await readUpgradeDefaultTemplates(context, "before") };
    const workbench = initialization?.workbench ?? await waitForOwnerWorkbench(context);
    state.workbenchReadiness = { schema_version: workbench.schema_version, catalog_revision: workbench.catalog_revision,
      channels: Object.keys(workbench.channels).length, observed_before_business_seed: true };
    const channelId = `internal_owner_${sample.marker.slice(-24)}`;
    const beforeCatalog = await ports.front("/api/llm/channels");
    assertUpgradeDefaultTemplateCatalog(beforeCatalog, state.sealedDefaultTemplates.before);
    const beforeSettings = await ports.front("/api/settings");
    assertUpgradeModelRoles(beforeSettings, state.sealedDefaultTemplates.before);
    state.originalModelRoles = clone(beforeSettings.roles);
    requireFact(!JSON.stringify(beforeCatalog).includes(channelId), "synthetic_channel_collision");
    await ports.front("/api/llm/channels", { original_channel_id: null, channel_id: channelId,
      provider_id: "synthetic_internal_owner", adapter: "openai", channel_role: "chat", enabled: true,
      base_url: provider.base_url, auth_kind: "bearer", api_key: provider.token, max_concurrent: 1, headers: {},
      models: [{ model_id: MODEL, provider_model: MODEL, operations: ["chat"], capabilities: ["tool_calling"], default_parameters: {} }],
      options: { api_variant: "openai_chat_completions" } });
    await ports.front("/api/settings", { channel_id: channelId, model_id: MODEL });
    state.binding = { channel_id: channelId, model_id: MODEL };
    state.localChannel = { channel_id: channelId, base_url: provider.base_url };
    const channelGuard = assertUpgradeDefaultTemplateCatalog(await ports.front("/api/llm/channels"), state.sealedDefaultTemplates.before, state.localChannel);
    const settings = await ports.front("/api/settings");
    channelGuard.model_role_guard = assertUpgradeModelRoles(settings, state.sealedDefaultTemplates.before, state.localChannel, state.originalModelRoles);
    requireFact(settings.roles?.primary_chat?.channel_id === channelId && settings.roles.primary_chat.model_id === MODEL,
      "local_primary_not_selected");
    return await completeSeed(context, state, ports, channelGuard);
  } catch (error) {
    state.phase = "held_no_replay";
    await provider.close();
    await persist(context, "before-failed", { schema_version: 1, evidence_class: EVIDENCE_CLASS,
      state: state.phase, ...savedTableFailureFields(error), provider_failure_code: model.failureCode ?? null,
      workbench_readiness: state.workbenchReadiness ?? null,
      native_rejection: context.ownerMutationRejection ?? (/^beichen\.frontend_embed_info: beichen\.[a-z_]+$/.test(error?.message ?? "")
        ? { command: "beichen.frontend_embed_info", code: error.message.split(": ")[1], semantic: error.semantic === true,
          command_binding_valid: error.commandBindingValid === true } : null),
      http_failure: error.httpObservation ?? null,
      local_provider_audit: model.audit, owner_evidence: model.evidence, provider_closed: true });
    throw new Error("owner_readback.before_failed_no_replay");
  }
}

export function configuredSeedContinuationSample(failure, catalog, settings, nonce, channelId) {
  requireFact(failure?.evidence_class === EVIDENCE_CLASS && failure.state === "held_no_replay"
    && failure.error_code === "owner_readback.request_rejected" && failure.provider_closed === true
    && failure.provider_failure_code === null && isDeepStrictEqual(failure.local_provider_audit, [])
    && isDeepStrictEqual(failure.owner_evidence, { seed: {}, readback: {} }), "configured_seed_original_failure_unproven");
  requireFact(/^[a-f0-9]{24}$/.test(nonce ?? "") && channelId === `internal_owner_${nonce}`, "configured_seed_fixture_binding_invalid");
  const channel = catalog?.channels?.find((item) => item.channel_id === channelId);
  requireFact(channel && catalog.channels.filter((item) => item.channel_id === channelId).length === 1, "configured_seed_channel_not_unique");
  assertOnlyLocalChannel(catalog, { channel_id: channelId, base_url: channel.base_url });
  requireFact(settings?.roles?.primary_chat?.channel_id === channelId && settings.roles.primary_chat.model_id === MODEL,
    "configured_seed_primary_binding_changed");
  return specimen(nonce);
}

export async function continueConfiguredBeforeUpgrade(context, { nonce, channelId }) {
  const key = contextKey(context);
  requireFact(!instances.has(key) && context.report.counters.original_update_attempts === 0,
    "configured_seed_continuation_already_attempted");
  requireFact(context.report.synthetic_identity?.person_id === context.identity.person_id
    && context.report.synthetic_identity.device_id === context.identity.device_id, "configured_seed_identity_changed");
  const failurePath = join(context.paths.root, "owner-readback-before-failed.json");
  const failureBytes = await readFile(failurePath), failure = JSON.parse(failureBytes.toString("utf8"));
  const ports = await productPorts(context);
  const beforeCatalog = await ports.front("/api/llm/channels"), beforeSettings = await ports.front("/api/settings");
  const sample = configuredSeedContinuationSample(failure, beforeCatalog, beforeSettings, nonce, channelId);
  const existing = beforeCatalog.channels.find((item) => item.channel_id === channelId);
  const model = new OwnerModel(sample), provider = await startProvider(model);
  const state = { model, provider, identity: clone(context.identity), phase: "configured_seed_continuation_started",
    binding: { channel_id: channelId, model_id: MODEL }, localChannel: { channel_id: channelId, base_url: provider.base_url },
    continuation: { provider_recreated_after_pre_dispatch_rejection: true, original_private_state_recovered: false,
      deterministic_specimen_from_original_channel_suffix: true, original_failure_path: failurePath,
      original_failure_sha256: digest(failureBytes), original_http_error_code_observed: null,
      original_request_statically_invalid_before_identity_queue_or_persistence: true,
      same_existing_channel_id: channelId, settings_post_replayed: false, channel_create_replayed: false } };
  instances.set(key, state); context.ownerState = state;
  try {
    await ports.front("/api/llm/channels", { original_channel_id: channelId, channel_id: channelId,
      provider_id: existing.provider_id, adapter: existing.adapter, channel_role: existing.channel_role,
      enabled: existing.enabled, base_url: provider.base_url, auth_kind: existing.auth_kind, api_key: provider.token,
      max_concurrent: existing.max_concurrent, headers: clone(existing.headers ?? {}), models: clone(existing.models), options: clone(existing.options ?? {}) });
    const catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
    const channelGuard = assertOnlyLocalChannel(catalog, state.localChannel);
    const preserved = (channel) => Object.fromEntries(["channel_id", "provider_id", "adapter", "channel_role", "enabled", "auth_kind",
      "max_concurrent", "headers", "models", "options"].map((name) => [name, channel[name]]));
    requireFact(isDeepStrictEqual(preserved(catalog.channels.find((item) => item.channel_id === channelId)), preserved(existing))
      && isDeepStrictEqual(catalog.channels.filter((item) => item.channel_id !== channelId), beforeCatalog.channels.filter((item) => item.channel_id !== channelId))
      && isDeepStrictEqual(settings, beforeSettings), "configured_seed_nonendpoint_configuration_changed");
    return await completeSeed(context, state, ports, channelGuard);
  } catch (error) {
    state.phase = "held_no_replay"; context.lastError = error;
    await provider.close();
    await persist(context, "before-continuation-failed", { schema_version: 1, evidence_class: EVIDENCE_CLASS,
      state: state.phase, error_code: safeError(error), http_failure: error.httpObservation ?? null,
      provider_failure_code: model.failureCode ?? null, local_provider_audit: model.audit,
      owner_evidence: model.evidence, provider_closed: true, continuation: state.continuation });
    throw new Error("owner_readback.before_continuation_failed_no_replay");
  }
}

export function validateReadonlyDiscoveryFailure(state, observed) {
  const terminal = observed?.terminal_pull?.data?.delivery, diagnostics = observed?.diagnostics?.data;
  requireFact(state?.phase === "held_no_replay" && state.model?.failed === true
    && state.model.failureCode === "owner_readback.provider_phase_invalid"
    && isDeepStrictEqual(state.model.steps, { seed: 2, readback: 0 })
    && isDeepStrictEqual(state.model.evidence, { seed: {}, readback: {} })
    && state.model.audit.length === 2 && state.model.audit[0].step === 0 && state.model.audit[1].step === 1,
  "new_conversation_original_model_unproven");
  const intent = state.model.conversationIntents?.[0];
  requireFact(intent?.stage === "accepted" && terminal?.delivery_id === intent.request_id
    && terminal.updates?.at(-1)?.kind === "failed" && diagnostics?.run_status === "failed"
    && diagnostics.lookup_status === "found" && isDeepStrictEqual(diagnostics.journal_mutations, [])
    && diagnostics.tools?.length === 9 && diagnostics.tools.every((tool, index) => tool.attempt_ordinal === index + 1
      && tool.tool_name === (index < 2 ? "beichen_list_capabilities" : "beichen_describe_capability")
      && tool.replayed === false && (index === 5 || index === 6
        ? tool.result_status === "failed" && tool.error_code === "HUB-CAPABILITY-UNKNOWN"
        : tool.result_status === "succeeded" && tool.error_code === null)), "new_conversation_original_terminal_unproven");
  return intent.request_id;
}

export async function beforeUpgradeAfterReadonlyDiscoveryFailure(context, { failedState, observed, nonce, channelId }) {
  const key = contextKey(context);
  requireFact(!instances.has(key) && context.report.counters.original_update_attempts === 0,
    "new_conversation_already_attempted");
  const originalRequest = validateReadonlyDiscoveryFailure(failedState, observed);
  requireFact(isDeepStrictEqual(context.identity, failedState.identity) && /^[a-f0-9]{24}$/.test(nonce)
    && channelId === `internal_owner_${nonce}`, "new_conversation_identity_or_fixture_changed");
  const failurePath = join(context.paths.root, "owner-readback-before-continuation-failed.json");
  const failureBytes = await readFile(failurePath), failure = JSON.parse(failureBytes.toString("utf8"));
  requireFact(failure.provider_closed === true && failure.error_code === "owner_readback.synthetic_provider_failed"
    && failure.provider_failure_code === failedState.model.failureCode
    && isDeepStrictEqual(failure.local_provider_audit, failedState.model.audit)
    && isDeepStrictEqual(failure.owner_evidence, failedState.model.evidence), "new_conversation_original_failure_changed");
  const ports = await productPorts(context), catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
  assertOnlyLocalChannel(catalog, { channel_id: channelId, base_url: failedState.provider.base_url });
  requireFact(settings.roles?.primary_chat?.channel_id === channelId && settings.roles.primary_chat.model_id === MODEL,
    "new_conversation_primary_changed");
  const requestId = ownerConversationRequestId("seed"), sample = specimen(nonce);
  sample.source_query += ` REQUEST_ID=${requestId}`;
  requireFact(sample.note === failedState.model.sample.note
    && sample.definition.protocol_id === failedState.model.sample.definition.protocol_id, "new_conversation_specimen_identity_changed");
  const model = new OwnerModel(sample); model.requestIds = { seed: requestId };
  const provider = await startProvider(model, { reuse: failedState.provider });
  const state = { model, provider, identity: clone(context.identity), phase: "new_normal_conversation_started",
    binding: clone(failedState.binding), localChannel: clone(failedState.localChannel),
    continuation: { kind: "new_normal_conversation_after_failed_readonly_discovery", original_request_id: originalRequest,
      original_terminal_retained_failed_without_ack: true, old_model_state_and_audit_preserved: true,
      original_failure_path: failurePath, original_failure_sha256: digest(failureBytes),
      provider_recreated_with_same_endpoint_and_token: true, channel_or_settings_posted: false,
      unique_source_query_bound_to_request_id: requestId, no_claim_of_resuming_original_run: true } };
  instances.set(key, state); context.ownerState = state;
  try { return await completeSeed(context, state, ports, assertOnlyLocalChannel(catalog, state.localChannel)); }
  catch (error) {
    state.phase = "held_no_replay"; context.lastError = error;
    await provider.close();
    await persist(context, "before-new-conversation-failed", { schema_version: 1, evidence_class: EVIDENCE_CLASS,
      state: state.phase, error_code: safeError(error), http_failure: error.httpObservation ?? null,
      provider_failure_code: model.failureCode ?? null, local_provider_audit: model.audit,
      owner_evidence: model.evidence, provider_closed: true, continuation: state.continuation });
    throw new Error("owner_readback.before_new_conversation_failed_no_replay");
  }
}

export async function finishCompletedSeedAfterCallerTerminalHold(context, { state, observed }) {
  const key = contextKey(context), intent = state?.model?.conversationIntents?.[0];
  requireFact(!instances.has(key) && state?.phase === "held_no_replay" && !state.model.failed
    && isDeepStrictEqual(state.model.steps, { seed: 8, readback: 0 }) && intent?.stage === "accepted"
    && isDeepStrictEqual(context.identity, state.identity) && context.report.counters.original_update_attempts === 0
    && !context.report.owner_http_commands.some((row) => row.path.endsWith("/terminal-ack")), "completed_seed_caller_hold_unproven");
  const delivery = observed?.terminal_pull?.data?.delivery;
  validateOwnerConversationTerminal(delivery, intent);
  requireFact(observed?.diagnostics?.data?.run_status === "completed", "completed_seed_diagnostics_unproven");
  const failurePath = join(context.paths.root, "owner-readback-before-new-conversation-failed.json");
  const bytes = await readFile(failurePath), failure = JSON.parse(bytes.toString("utf8"));
  requireFact(failure.error_code === "owner_readback.conversation_terminal_not_completed" && failure.provider_closed === true
    && failure.provider_failure_code === null && isDeepStrictEqual(failure.local_provider_audit, state.model.audit)
    && isDeepStrictEqual(failure.owner_evidence, state.model.evidence), "completed_seed_failure_attachment_changed");
  instances.set(key, state); context.ownerState = state;
  state.phase = "completed_seed_terminal_caller_correction";
  state.continuation.terminal_caller_correction = { kind: "external_caller_nonexistent_delivery_person_field",
    product_conversation_was_completed: true, original_failure_path: failurePath, original_failure_sha256: digest(bytes),
    original_seed_model_and_evidence_reused: true, conversation_send_replayed: false, seed_tools_replayed: false };
  const ports = await productPorts(context);
  try {
    intent.stage = "terminal_completed";
    await appendFile(join(context.paths.root, "owner-conversation-intents.jsonl"), JSON.stringify(intent) + "\n");
    state.terminalAckAttempted = true;
    const acknowledgement = await ports.bridge("/api/agent/v1/beichen/conversation/terminal-ack", { delivery_id: intent.request_id });
    requireFact(acknowledgement.acknowledged === true, "terminal_not_acknowledged");
    intent.stage = "acknowledged";
    await appendFile(join(context.paths.root, "owner-conversation-intents.jsonl"), JSON.stringify(intent) + "\n");
    state.conversation = { request_id: intent.request_id, terminal: "completed", acknowledged: true,
      local_provider_calls: state.model.steps.seed, real_provider_calls: 0 };
    const previous = state.provider;
    state.provider = await startProvider(state.model, { reuse: previous });
    (state.closedProviders ??= []).push(previous);
    return await completeSeedAfterConversation(context, state, ports, assertOnlyLocalChannel(await ports.front("/api/llm/channels"), state.localChannel));
  } catch (error) {
    state.phase = "held_no_replay"; context.lastError = error;
    if (state.closedProviders?.length) await state.provider.close();
    await persist(context, "before-terminal-correction-failed", { schema_version: 1, evidence_class: EVIDENCE_CLASS,
      state: state.phase, error_code: safeError(error), http_failure: error.httpObservation ?? null,
      provider_failure_code: state.model.failureCode ?? null, local_provider_audit: state.model.audit,
      owner_evidence: state.model.evidence, continuation: state.continuation });
    throw new Error("owner_readback.before_terminal_correction_failed_no_replay");
  }
}

export async function finishSeedAfterNativeSerializationHold(context, state) {
  const key = contextKey(context);
  requireFact(!instances.has(key) && state.phase === "held_no_replay" && state.conversation?.acknowledged === true
    && state.model.steps.seed === 8 && !state.model.failed && state.memory && state.catalog && state.inventory,
    "completed_seed_native_tail_unproven");
  instances.set(key, state); context.ownerState = state;
  state.continuation.native_baseline_recovered_readonly_from_original_intents = true;
  const nativeOwners = await recoverNativeOwnersFromCommittedIntents(context);
  const previous = state.provider;
  state.provider = await startProvider(state.model, { reuse: previous });
  (state.closedProviders ??= []).push(previous);
  const ports = await productPorts(context);
  return persistSeedAfterNativeOwners(context, state, nativeOwners, assertOnlyLocalChannel(await ports.front("/api/llm/channels"), state.localChannel));
}

export function bindSeedForProgramUpdate(context, state) {
  requireFact(state?.phase === "seed_completed" && state.conversation?.acknowledged === true
    && state.nativeOwners?.phase === "seed_completed" && state.savedConfigurationPhase === "seed_completed"
    && context.report.owner_readback?.before?.status === "passed",
  "original_seed_state_required");
  assert.deepEqual(context.identity, state.identity);
  const key = contextKey(context);
  requireFact(!instances.has(key) || instances.get(key) === state, "different_seed_state_already_bound");
  instances.set(key, state);
  context.ownerState = state;
  context.nativeOwnerState = state.nativeOwners;
}

export async function afterUpgrade(context) {
  const key = contextKey(context); const state = instances.get(key);
  requireFact(state?.phase === "seed_completed" && state.savedConfigurationPhase === "seed_completed", "original_seed_state_required");
  requireFact(state.sealedDefaultTemplates?.before && state.originalModelRoles, "upgrade_default_before_policy_evidence_required");
  state.phase = "readback_started";
  let preservation;
  try {
    assert.deepEqual(context.identity, state.identity);
    const initialization = context.m00InitializationOwner ? await observeUpgradeOwnerInitialization(context, "after_upgrade") : null;
    const ports = await productPorts(context, { observedFrontend: initialization?.frontend });
    state.sealedDefaultTemplates.after = await readUpgradeDefaultTemplates(context, "after");
    const channelGuard = assertUpgradeDefaultTemplateCatalog(await ports.front("/api/llm/channels"), state.sealedDefaultTemplates.after, state.localChannel);
    const settings = await ports.front("/api/settings");
    channelGuard.model_role_guard = assertUpgradeModelRoles(settings, state.sealedDefaultTemplates.after, state.localChannel,
      state.originalModelRoles, state.sealedDefaultTemplates.before);
    requireFact(settings.roles?.primary_chat?.channel_id === state.binding.channel_id
      && settings.roles.primary_chat.model_id === MODEL, "model_binding_not_retained");
    const memory = await sourceRecord(ports, state.model.sample.source_query);
    state.model.ownerResponses.readback.native_source_projection = clone(memory);
    const memoryProjectionUpgrade = assertFormalMemoryPreserved(state.memory, memory);
    const catalogResponse = await ports.front("/api/sequence");
    const catalog = registeredCatalog(catalogResponse, state.model.sample);
    state.model.ownerResponses.readback.native_registered_definition = catalogResponse.protocols
      .find((item) => item.protocol_id === state.model.sample.definition.protocol_id);
    assert.deepEqual(catalog, state.catalog);
    const inventory = await candidateInventory(candidateRoot(context, state.model.evidence.seed.candidate_id));
    assert.deepEqual(inventory, state.inventory);
    if (!initialization) await waitForOwnerWorkbench(context);
    const savedConfiguration = await readSavedOwnerConfiguration(context, ports);
    savedConfiguration.meme_fixture = clone(state.savedMemeFixture);
    state.model.ownerResponses.readback.saved_user_configuration = clone(savedConfiguration);
    const availability = normalizeUpgradeDefaultAvailability(state.savedOwnerConfiguration, savedConfiguration,
      state.sealedDefaultTemplates.before, state.sealedDefaultTemplates.after);
    const savedConfigurationComparison = assertSavedOwnerConfiguration(state.savedOwnerConfiguration, availability.comparison);
    const completed = await conversation(ports, state.model, "readback", context.identity, context);
    const nativeOwners = await readNativePersistentOwners(context, state.nativeOwners);
    if (state.lastReopenedProcess) requireFact(nativeOwners.identity.process.pid !== state.lastReopenedProcess.pid
      || nativeOwners.identity.process.creation_ticks_utc !== state.lastReopenedProcess.creation_ticks_utc, "native_upgrade_process_not_reopened");
    const nativeArtifact = await nativeOwnerArtifact(context, "after", nativeOwners);
    await state.provider.close();
    state.phase = "readback_completed";
    state.readbackSavedOwnerConfiguration = clone(savedConfiguration);
    const artifact = await ownerArtifact(context, "after", state.model.ownerResponses.readback);
    preservation = await persist(context, "after", { kind: "internal_release_owner_readback", version: 1,
      phase: "after_upgrade", status: "passed", schema_version: 1, evidence_class: EVIDENCE_CLASS, state: state.phase,
      scope: context.report.code_payload_changed ? "same_schema_program_update_with_nonempty_original_owner_data"
        : "same_product_bytes_manifest_probe_with_nonempty_original_owner_data", owner_response_artifact: artifact,
      auth_mode: "normal", same_person_device_and_data_root: true, original_memory_projection_unchanged: true,
      memory_projection_upgrade: memoryProjectionUpgrade,
      persona_runtime_observation: savedConfigurationComparison.persona_runtime_observation,
      derived_account_binding_refreshes: savedConfigurationComparison.derived_account_binding_refreshes,
      model_channel_guard: channelGuard,
      saved_user_configuration: { ...savedConfigurationSummary(savedConfiguration, state.savedWorkbenchFixture),
        original_public_values_unchanged: availability.changes.length === 0, user_configuration_preserved: true,
        public_values_equal_except_proved_default_availability: true, default_availability_projection_changes: availability.changes,
        baseline_snapshot_sha256: digest(state.savedOwnerConfiguration) },
      ...(state.continuation ? { continuation: state.continuation } : {}),
      original_material_bytes_unchanged: true, original_registration_unchanged: true, model_binding_retained: true,
      ...state.model.evidence.readback, registered_catalog: catalog, candidate_files: inventory,
      conversation: completed, provider_closed: true, local_provider_audit: state.model.audit,
      native_persistent_owners: nativeOwnerSummary(nativeOwners), native_owner_response_artifact: nativeArtifact,
      native_owner_intents_artifact: context.nativeOwnerIntentsArtifact ?? join(context.paths.root, "native-persistent-owner-intents.jsonl"),
      limits: ["synthetic_model_not_real_provider_quality", "read_only_tool_composition_not_arbitrary_skill_or_mcp",
        "same_contract_program_update_not_cross_schema_or_cross_machine_recovery"] });
  } catch (error) {
    state.phase = "held_no_replay";
    await state.provider.close();
    const partialArtifact = await ownerArtifact(context, "after-failed", state.model.ownerResponses.readback);
    await persist(context, "after-failed", { schema_version: 1, evidence_class: EVIDENCE_CLASS,
      state: state.phase, ...savedTableFailureFields(error), provider_failure_code: state.model.failureCode ?? null,
      http_failure: error.httpObservation ?? null,
      owner_response_artifact: partialArtifact,
      local_provider_audit: state.model.audit, owner_evidence: state.model.evidence, provider_closed: true });
    throw new Error("owner_readback.after_failed_no_replay");
  }
  // Optional execution evidence must not rewrite the completed preservation verdict.
  if (context.report.startup_protocol !== 2) await runOptionalInstalledCpuSpeech(context, preservation);
  return preservation;
}

export function restoredCommittedOwnerBaseline(before, responses, nativeBefore, intents, models) {
  requireFact(before?.status === "passed" && before.phase === "before_upgrade" && before.auth_mode === "normal"
    && before.conversation?.acknowledged === true && before.conversation.local_provider_calls === 8
    && nativeBefore?.status === "passed" && nativeBefore.phase === "seed_readback", "supplement_original_baseline_missing");
  const memory = responses?.native_source_projection, nonce = /^OWNER_RELEASE_([a-f0-9]{24}) /.exec(memory?.content_preview ?? "")?.[1];
  const sample = specimen(nonce);
  requireFact(memory.record_id === before.memory?.record_id && digest(memory) === before.memory.projection_sha256
    && digest(sample.note) === before.note?.content_sha256, "supplement_original_memory_binding_changed");
  const templateIntent = intents.filter((row) => row.command === "notebook.template_commit");
  requireFact(templateIntent.length === 1 && templateIntent[0].intent.template_id === nativeBefore.notebook.template.id,
    "supplement_original_template_intent_missing");
  const notebook = nativeBefore.notebook;
  const office = Object.fromEntries(["workbook", "deck"].map((kind) => {
    const entry = notebook.office[kind];
    return [kind, { document: clone(entry.document), receipt: clone(entry.receipt),
      native_format: new TextDecoder().decode(models.officeNative.encodeNativeOfficeDocument(entry.document.nativeDocument)) }];
  }));
  return { sample, memory: clone(memory), catalog: clone(before.registered_catalog), inventory: clone(before.candidate_files),
    savedOwnerConfiguration: clone(responses.saved_user_configuration),
    seedEvidence: Object.fromEntries(["candidate_id", "material_manifest_sha256", "note", "registration", "execution"]
      .map((name) => [name, clone(before[name])])),
    nativeOwners: { phase: "seed_completed", owner: clone(nativeBefore.identity),
      notebook: { document: clone(notebook.document), receipt: clone(notebook.receipt),
        native_format: models.notebook.encodeNative(notebook.document), template: clone(notebook.template),
        template_operation_id: templateIntent[0].intent.operation_id, checkpoint: clone(notebook.checkpoint), office },
      media: clone(nativeBefore.multimedia.native_snapshot), education: { instance_id: nativeBefore.education.instance_id,
        revision: nativeBefore.education.document_revision, state: clone(nativeBefore.education.validated_state) } } };
}

export async function readCommittedUpgradeDefaultTemplates(context, baseline) {
  const binding = context.committedContinuation, seals = context.report.seals, role = context.committedBeforeRoleStorage;
  requireFact(binding?.validated === true && binding.source_build_id === seals?.baseline_build
    && binding.source_manifest_sha256 === seals.baseline_manifest_sha256 && binding.candidate_build_id === seals.candidate_build
    && binding.candidate_manifest_sha256 === seals.candidate_manifest_sha256
    && role?.source === "original_committed_backup_inventory" && typeof role.absent === "boolean"
    && /^[a-f0-9]{64}$/.test(binding.inventory_sha256 ?? "") && role.inventory?.sha256 === binding.inventory_sha256
    && nativePathKey(role.inventory.path) === nativePathKey(join(context.paths.backup,
      `yichen-upgrade-${binding.session_id}`, "backup-inventory.json"))
    && role.person_id === baseline.nativeOwners.owner.person_id && role.device_id === baseline.nativeOwners.owner.device_id
    && role.build_id === seals.baseline_build && baseline.nativeOwners.owner.build_id === seals.baseline_build
    && nativePathKey(role.path) === nativePathKey(join(context.paths.data, "sidecars/beichen", role.person_id,
      "runtime_state/beichen_hub/native_frontend.json")), "supplement_default_source_binding_changed");
  const installation = join(context.paths.backup, `yichen-upgrade-${binding.session_id}`, "old-program");
  const before = { ...await readInstalledCpuDefaultTemplates({ ...context, paths: { ...context.paths, installation } },
    { build_id: seals.baseline_build, manifest_sha256: seals.baseline_manifest_sha256 }), side: "before", role_storage: clone(role) };
  return { before, after: await readUpgradeDefaultTemplates(context, "after") };
}

export async function readCommittedOwnerPreservation(context, baseline) {
  requireFact(context.committedContinuation?.validated === true && context.continuationPhase === "readonly_preservation",
    "supplement_committed_context_required");
  const ports = await productPorts(context), original = baseline.savedOwnerConfiguration;
  const sealedDefaultTemplates = await readCommittedUpgradeDefaultTemplates(context, baseline);
  const catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
  const primary = settings.roles?.primary_chat, originalChannel = catalog.channels?.find((row) => row.channel_id === primary?.channel_id);
  requireFact(primary?.model_id === MODEL && originalChannel, "supplement_original_primary_missing");
  const expectedPrimary = { channel_id: primary.channel_id, base_url: originalChannel.base_url };
  const channelGuard = assertUpgradeDefaultTemplateCatalog(catalog, sealedDefaultTemplates.after, expectedPrimary);
  channelGuard.model_role_guard = assertUpgradeModelRoles(settings, sealedDefaultTemplates.after, expectedPrimary,
    original.beichen.roles, sealedDefaultTemplates.before);
  const responses = {}, memory = await sourceRecord(ports, baseline.sample.source_query);
  responses.native_source_projection = clone(memory);
  await ownerArtifact(context, "supplement-memory-observed", responses);
  const memoryUpgrade = assertFormalMemoryPreserved(baseline.memory, memory);
  const catalogResponse = await ports.front("/api/sequence");
  responses.native_registered_definition = catalogResponse.protocols.find((item) => item.protocol_id === baseline.sample.definition.protocol_id);
  const registered = registeredCatalog(catalogResponse, baseline.sample);
  assert.deepEqual(registered, baseline.catalog);
  const inventory = await candidateInventory(candidateRoot(context, baseline.seedEvidence.candidate_id));
  assert.deepEqual(inventory, baseline.inventory);
  await waitForOwnerWorkbench(context);
  const saved = await readSavedOwnerConfiguration(context, ports);
  saved.meme_fixture = clone(original.meme_fixture);
  responses.saved_user_configuration = clone(saved);
  await ownerArtifact(context, "supplement-preservation-observed", responses);
  const availability = normalizeUpgradeDefaultAvailability(original, saved, sealedDefaultTemplates.before, sealedDefaultTemplates.after);
  const savedConfigurationComparison = assertSavedOwnerConfiguration(original, availability.comparison);
  const owner = await nativeOwnerScope(context), expected = baseline.nativeOwners;
  assert.deepEqual(savedFields(owner, ["person_id", "device_id", "workspace_id"]),
    savedFields(expected.owner, ["person_id", "device_id", "workspace_id"]));
  requireFact(!isDeepStrictEqual(owner.process, expected.owner.process)
    && isDeepStrictEqual(owner.process, context.committedContinuation.target_process)
    && owner.build_id === context.committedContinuation.candidate_build_id, "supplement_target_process_changed");
  // The retained old receipt has no auth_epoch. Use a newly granted normal scope,
  // compare all original business values, and do not manufacture an epoch comparison.
  const notebook = await readNotebook(context, owner, expected.notebook, await loadNativeOwnerModels(), false);
  const media = await context.call("multimedia_playlists_load", "multimedia.playlists.load", {
    expected_person_id: owner.person_id, expected_workspace_id: owner.workspace_id });
  assert.deepEqual(media, expected.media);
  const education = await readEducation(context, owner, expected.education, await loadNativeOwnerModels());
  const nativeOwners = { kind: "native_persistent_owner_readback", version: 1, phase: "after_upgrade", status: "passed",
    identity: owner, notebook, multimedia: { owner: "yichen.multimedia", native_snapshot: media }, education,
    limits: ["Original notebook auth_epoch was not retained and was not compared; current scope is normally authenticated.",
      "Only original retained business values are compared. No installer, seed, mutation or login is replayed."] };
  const nativeArtifact = await nativeOwnerArtifact(context, "after", nativeOwners);
  const artifact = await ownerArtifact(context, "supplement-preservation", responses);
  const proof = { schema_version: 1, kind: "committed_owner_readonly_preservation", status: "passed",
    original_binding: clone(context.committedContinuation), memory_projection_upgrade: memoryUpgrade,
    persona_runtime_observation: savedConfigurationComparison.persona_runtime_observation,
    derived_account_binding_refreshes: savedConfigurationComparison.derived_account_binding_refreshes,
    all_original_public_configuration_compared_before_test_changes: true,
    original_notebook_auth_epoch: { retained: false, compared: false }, native_owner_response_artifact: nativeArtifact,
    owner_response_artifact: artifact, native_persistent_owners: nativeOwnerSummary(nativeOwners),
    saved_user_configuration: { ...savedConfigurationSummary(saved, null),
      original_public_values_unchanged: availability.changes.length === 0, user_configuration_preserved: true,
      public_values_equal_except_proved_default_availability: true, default_availability_projection_changes: availability.changes,
      baseline_snapshot_sha256: digest(original) }, business_mutations: 0 };
  await writeFile(join(context.paths.root, "owner-preservation-readonly.json"), JSON.stringify(proof, null, 2) + "\n", { flag: "wx" });
  context.continuationPhase = "readonly_preservation_passed";
  return { proof, responses, nativeOwners, originalChannel, catalog, settings, channelGuard, registered, inventory,
    sealedDefaultTemplates, savedOwnerConfiguration: clone(saved) };
}

export function committedSyntheticPrimaryUpdate(baseline, preservation, provider) {
  const original = preservation.originalChannel;
  requireFact(preservation.proof?.status === "passed" && original?.channel_id === `internal_owner_${baseline.sample.marker.slice(-24)}`
    && /^http:\/\/127\.0\.0\.1:[0-9]+\/v1$/.test(provider?.base_url ?? "")
    && /^nonsecret-internal-owner-[a-f0-9]{48}$/.test(provider?.token ?? ""), "supplement_original_channel_binding_changed");
  assert.deepEqual(savedChannel(original), baseline.savedOwnerConfiguration.beichen.channels[original.channel_id]);
  return { ...savedChannel(original), original_channel_id: original.channel_id, base_url: provider.base_url, api_key: provider.token };
}

export async function runIndependentCommittedOwnerReadback(context, baseline, preservation) {
  requireFact(context.continuationPhase === "readonly_preservation_passed" && preservation.proof?.status === "passed",
    "supplement_preservation_first_required");
  const key = contextKey(context);
  requireFact(!instances.has(key), "supplement_owner_context_already_bound");
  context.continuationPhase = "new_readback_attempted_no_replay";
  const channelId = preservation.originalChannel.channel_id;
  const model = new OwnerModel(baseline.sample);
  model.evidence.seed = clone(baseline.seedEvidence); model.sourceId = baseline.memory.record_id;
  const respond = model.response.bind(model);
  model.response = (body) => {
    requireFact(userText(body.messages?.findLast((item) => item?.role === "user"))
      .includes(`${baseline.sample.marker} INTERNAL_OWNER_PHASE=readback`), "supplement_seed_dispatch_forbidden");
    return respond(body);
  };
  const provider = await startProvider(model), original = preservation.originalChannel;
  const state = { model, provider, identity: clone(context.identity), phase: "independent_committed_readback",
    localChannel: { channel_id: channelId, base_url: provider.base_url }, binding: { channel_id: channelId, model_id: MODEL },
    savedConfigurationPhase: "seed_completed", sealedDefaultTemplates: preservation.sealedDefaultTemplates,
    savedOwnerConfiguration: clone(baseline.savedOwnerConfiguration), readbackSavedOwnerConfiguration: clone(preservation.savedOwnerConfiguration),
    originalModelRoles: clone(baseline.savedOwnerConfiguration.beichen.roles) };
  instances.set(key, state); context.ownerState = state;
  const intentPath = join(context.paths.root, "supplement-test-configuration-intents.jsonl");
  const record = async (operation, details) => appendFile(intentPath, JSON.stringify({ operation, ...details,
    stage: "dispatch_attempted_not_acknowledged", observed_at_utc: new Date().toISOString() }) + "\n");
  try {
    const ports = await productPorts(context);
    const update = committedSyntheticPrimaryUpdate(baseline, preservation, provider);
    await writeFile(intentPath, "", { flag: "wx" });
    await record("replace_owned_synthetic_loopback", { channel_id: channelId, endpoint: provider.base_url,
      original_key_read: false, changed_fields: ["base_url", "api_key"], channel_id_model_and_roles_unchanged: true });
    await ports.front("/api/llm/channels", update);
    const catalog = await ports.front("/api/llm/channels"), settings = await ports.front("/api/settings");
    const guard = assertUpgradeDefaultTemplateCatalog(catalog, state.sealedDefaultTemplates.after, state.localChannel);
    guard.model_role_guard = assertUpgradeModelRoles(settings, state.sealedDefaultTemplates.after, state.localChannel,
      state.originalModelRoles, state.sealedDefaultTemplates.before);
    assert.deepEqual(catalog.channels.map(savedChannel), preservation.catalog.channels
      .map((row) => savedChannel(row.channel_id === channelId ? { ...row, base_url: provider.base_url } : row)));
    assert.deepEqual(settings.roles, preservation.settings.roles);
    const configurationChanges = { original_values_verified_before_changes: true, original_channel_id: original.channel_id,
      original_channel_changed_fields: ["base_url", "api_key"], original_channel_id_and_models_retained: true,
      original_private_key_read: false, original_private_key_replaced: true, replacement_scope: "bound_verifier_owned_synthetic_channel_only",
      channels_created: 0, channels_deleted: 0,
      new_independent_loopback_provider: true, original_provider_reused: false,
      role_changes: [], roles_before: clone(preservation.settings.roles), roles_after: clone(settings.roles) };
    await writeFile(join(context.paths.root, "supplement-test-configuration.json"), JSON.stringify(configurationChanges, null, 2) + "\n", { flag: "wx" });
    requireFact(context.report.counters.new_readback_tasks === 0, "supplement_conversation_already_attempted_no_replay");
    context.report.counters.new_readback_tasks = 1;
    const completed = await conversation(ports, model, "readback", context.identity, context);
    const artifact = await ownerArtifact(context, "after", { ...preservation.responses, ...model.ownerResponses.readback });
    await provider.close();
    const result = await persist(context, "after", { kind: "internal_release_owner_readback", version: 1,
      schema_version: 1, phase: "after_upgrade", status: "passed", auth_mode: "normal", state: "readback_completed",
      evidence_class: EVIDENCE_CLASS, scope: "committed_transaction_independent_post_hold_acceptance",
      same_person_device_and_data_root: true, original_memory_projection_unchanged: true,
      memory_projection_upgrade: preservation.proof.memory_projection_upgrade,
      persona_runtime_observation: preservation.proof.persona_runtime_observation,
      derived_account_binding_refreshes: preservation.proof.derived_account_binding_refreshes,
      saved_user_configuration: { ...preservation.proof.saved_user_configuration,
        comparison_completed_before_explicit_test_configuration_changes: true },
      original_material_bytes_unchanged: true, original_registration_unchanged: true,
      owner_response_artifact: artifact, native_owner_response_artifact: preservation.proof.native_owner_response_artifact,
      native_persistent_owners: preservation.proof.native_persistent_owners,
      native_owner_intents_artifact: context.originalNativeIntentsArtifact,
      original_notebook_auth_epoch: { retained: false, compared: false },
      model_channel_guard: guard, ...model.evidence.readback, conversation: completed,
      registered_catalog: preservation.registered, candidate_files: preservation.inventory,
      provider_closed: true, local_provider_audit: model.audit, explicit_test_configuration_changes: configurationChanges,
      continuation: { original_binding: clone(context.committedContinuation), original_hold_unchanged: true,
        original_seed_replayed: false, original_installer_replayed: false, new_readback_tasks: 1,
        original_provider_reused: false } });
    state.phase = "readback_completed";
    context.continuationPhase = "new_readback_completed";
    return result;
  } catch (error) {
    state.phase = "held_no_replay";
    context.report.independent_readback_failure = { error_code: safeError(error), provider_failure_code: model.failureCode ?? null,
      local_provider_audit: clone(model.audit), owner_evidence: clone(model.evidence),
      new_readback_tasks: context.report.counters.new_readback_tasks, automatic_retries: 0 };
    throw error;
  } finally { await provider.close(); }
}
