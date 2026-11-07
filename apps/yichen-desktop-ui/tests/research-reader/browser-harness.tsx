import { Activity } from "react";
import { createRoot } from "react-dom/client";
import { mockIPC } from "@tauri-apps/api/mocks";
import { scopedRuntime } from "./test-ports.js";
import { bindComponentStandardToolRequirements } from "../../src/components/component-standard-tool-authority.js";
import { acquireComponentInstanceResource, acquireComponentInstanceService } from "../../src/components/component-instance-resource-owner.js";
import { registerComponentProjectionHandoff, runComponentProjectionTransition, synchronizeComponentProjectionHandoff } from "../../src/components/component-projection-handoff.js";
import { componentRenderers } from "../../../../components/system/yichen.research_reader/frontend/index.js";
import type { ResearchReaderController } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { createReaderHostPorts } from "../../../../components/system/yichen.research_reader/frontend/host-ports.js";
import { createDemoPackage, type ReadingMode } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import manifest from "../../../../components/system/yichen.research_reader/component.json";
import { questionFixture } from "./question-fixture.js";
import { beginQuestionCorrection, writeQuestionCorrectionForm, writeQuestionCorrectionMetadata } from "../../../../components/system/yichen.research_reader/frontend/domain/question-correction.js";
import { sealQuestionTaskTarget, writeQuestionTaskAnswer } from "../../../../components/system/yichen.research_reader/frontend/domain/question-target.js";
import { bindReaderExecution } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import "../../src/design/tokens.css";
import "../../../../components/system/yichen.research_reader/frontend/reader.css";

// Only this test IPC backend is synthetic; renderer, ownership, grants and tool clients are real.
const componentId = manifest.component_id;
const storageKey = "education-isolated-test-files";
const stored = JSON.parse(localStorage.getItem(storageKey) ?? "{}") as Record<string, number[]>;
let selected = { name: "course.txt", bytes: new TextEncoder().encode("Shared original text.\n\n第二段研究材料。") };
let cancelNextPicker = false;
let instanceId = "reader-browser-a";
let scope = createScope(instanceId);
let projection = "window";
let root = createRoot(document.getElementById("app")!);
const calls: string[] = [];
let maxFileBytes = 0, releases = 0, activeWorkers = 0;
const resourceFiles = new Map<string, number[]>();
const NativeWorker = globalThis.Worker;
class TrackedWorker extends NativeWorker {
  private released = false;
  constructor(url: string | URL, options?: WorkerOptions) { super(url, options); activeWorkers++; }
  override terminate() { if (!this.released) { this.released = true; activeWorkers--; } super.terminate(); }
}
globalThis.Worker = TrackedWorker;

function createScope(id: string) {
  const result = scopedRuntime(id, {
    registerProjectionHandoff: registerComponentProjectionHandoff,
    acquireInstanceResource: acquireComponentInstanceResource,
    acquireInstanceService: acquireComponentInstanceService,
  });
  bindComponentStandardToolRequirements(result.runtime, componentId, manifest.content.tool_requirements.map(requirement => ({ packageId: requirement.package_id, featureSlices: [...requirement.feature_slices].sort() })));
  return result;
}

mockIPC(async (command, args) => {
  calls.push(command);
  if (command === "plugin:dialog|open") {
    if (cancelNextPicker) { cancelNextPicker = false; return null; }
    return `I:/synthetic-education-fixture/${selected.name}`;
  }
  const request = (args !== undefined && !Array.isArray(args) && "request" in args ? args.request : null) as { protocol_version: unknown; trace: unknown; command_id: string; payload: Record<string, unknown> } | null;
  if (!request) throw new Error(`Unexpected command ${command}`);
  const input = request.payload;
  let data: unknown;
  if (command.startsWith("component_user_data_")) {
    if (input.component_id !== componentId) throw new Error("test.component_scope_mismatch");
    const path = String(input.relative_path);
    if (command === "component_user_data_read") data = { bytes: stored[path] ?? null };
    else if (command === "component_user_data_atomic_replace") {
      const values = input.bytes as number[];
      if (values.length > 240 * 1024 || new TextEncoder().encode(JSON.stringify(request)).byteLength >= 1024 * 1024) throw new Error("test.native_budget_exceeded");
      maxFileBytes = Math.max(maxFileBytes, values.length); stored[path] = values;
      localStorage.setItem(storageKey, JSON.stringify(stored)); data = {};
    } else if (command === "component_user_data_list") {
      data = { entries: Object.entries(stored).filter(([key]) => key.startsWith(`${path}/`) && !key.slice(path.length + 1).includes("/")).map(([key, value]) => ({ name: key.slice(path.length + 1), kind: "file", size_bytes: value.length })) };
    } else if (command === "component_user_data_delete") { delete stored[path]; localStorage.setItem(storageKey, JSON.stringify(stored)); data = {}; }
    else throw new Error(`Unexpected user data command ${command}`);
  } else if (command === "system_file_picker_register") {
    const selection = input.request as { request_id: string };
    data = { request_id: selection.request_id, status: "selected", selection_id: "test-selection", items: [{ item_ref: "test-file-reference", display_name: selected.name, kind: "file", size_bytes: selected.bytes.byteLength }], expires_at_unix_ms: Date.now() + 60_000 };
  } else if (command === "system_file_picker_read") {
    const read = input.read as { offset: number; max_bytes: number; reference_id: string };
    const offset = read.offset; const bytes = selected.bytes.slice(offset, offset + read.max_bytes);
    data = { reference_id: read.reference_id, offset, bytes: Array.from(bytes), end_of_file: offset + bytes.length >= selected.bytes.length };
  } else if (command === "component_file_picker_prepare_asset_reference") {
    if (input.component_id !== componentId || input.instance_id !== instanceId || input.item_ref !== "test-file-reference") throw new Error("test.component_source_scope_mismatch");
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", selected.bytes.slice().buffer));
    data = { asset_id: input.asset_id, handle: { handle_id: "wai-v1-browser-synthetic-source", kind: "file", mime_type: "application/octet-stream", display_name: selected.name,
      sha256: [...digest].map(value => value.toString(16).padStart(2, "0")).join(""), size_bytes: selected.bytes.byteLength, expires_at_unix_ms: Date.now() + 3_600_000 } };
  } else if (command === "system_file_picker_save_resource_file") {
    const owner = input.component_scope as { component_id: string; instance_id: string };
    if (owner.component_id !== componentId || owner.instance_id !== instanceId) throw new Error("test.resource_scope_mismatch");
    const file = input.file as { suggested_name: string; bytes: number[] };
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", Uint8Array.from(file.bytes).buffer));
    const sha256 = [...digest].map(value => value.toString(16).padStart(2, "0")).join("");
    const relativePath = `resource-data/test-person/${componentId}/${sha256}/${file.suggested_name}`;
    resourceFiles.set(relativePath, [...file.bytes]);
    data = { file: { status: "saved", display_name: file.suggested_name, size_bytes: file.bytes.length, failure: null, message_key: "system_file_picker.resource_file.saved" }, relative_path: relativePath, sha256 };
  } else if (command === "system_file_picker_release") { releases++; data = { released_item_refs: ["test-file-reference"] }; }
  else if (command === "yichen_diagnostic_record") data = {};
  else throw new Error(`Unexpected command ${command}`);
  return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id, outcome: { status: "succeeded", data } };
});

// The map key is an explicit author contract, not a host-created alternate entry.
const author = await componentRenderers["renderer.yichen_research_reader_main"]();

function mount() {
  document.getElementById("app")!.dataset.projection = projection;
  document.getElementById("app")!.dataset.windowHostEffects = "connected";
  root.render(<Activity mode="visible"><author.default runtime={scope.runtime} instanceId={instanceId} workspaceId="test-workspace" viewportStyleId="yichen.research_reader.style.reading" /></Activity>);
}
function controller() {
  const lease = scope.runtime.acquireInstanceService!<ResearchReaderController>("research_reader.controller.v1", () => { throw new Error("Controller has not mounted"); });
  const value = lease.value; lease.release(); return value;
}
mount();

const harness = {
  snapshot: () => {
    const state = controller().getSnapshot();
    return { loaded: state.loaded, page: state.page, questionDraft: state.questionDraft, storageState: state.storageState,
      title: state.package.meta.title, synthetic: state.package.meta.synthetic, prepared: state.preparedSource,
      session: state.session, taskDraft: state.taskDraft, questionOptions: state.questionOptions, questions: state.questions,
      answerPresentation: state.answerPresentation, busy: state.busy, error: state.error, lastExportPath: state.lastExportPath,
      packageRevision: state.package.meta.revision, taskOwner: state.taskOwner };
  },
  selectText: (name: string, text: string) => { selected = { name, bytes: new TextEncoder().encode(text) }; },
  selectPackage: (mode: ReadingMode = "academic") => { selected = { name: "synthetic-reading-package.json", bytes: new TextEncoder().encode(JSON.stringify(createDemoPackage(mode))) }; },
  cancelNextPicker: () => { cancelNextPicker = true; },
  selectNewerPackage: () => { const pkg = createDemoPackage("academic"); pkg.meta.revision = 2; selected = { name: "synthetic-reading-package-r2.json", bytes: new TextEncoder().encode(JSON.stringify(pkg)) }; },
  injectFixtureAnswer: () => { const fixture = questionFixture(controller().getSnapshot().package); controller().acceptQuestionAnswer(fixture.context, fixture.answer); },
  async seedCorrection() {
    const current = controller(), fixture = questionFixture(current.getSnapshot().package);
    current.setQuestionDraft("核对并明确采纳本合成材料的纠错候选");
    current.setQuestionOptions({ ...current.getSnapshot().questionOptions, outputTargets: ["explanation", "correction"] });
    const entry = await current.prepareQuestionTask(), registry = current.taskDocumentRegistry(), loaded = await registry.load(entry);
    if (loaded.document.kind !== "question") throw new Error("test.question_target_required");
    let target = writeQuestionTaskAnswer(loaded.document.target, { mutationId: "ui.answer", expectedRevision: 1, answer: { ...fixture.answer, questionRef: entry.requestRef, targetRef: entry.targetRef } }).target;
    target = beginQuestionCorrection(target, { mutationId: "ui.correction", expectedRevision: target.revision }, fixture.pkg).target;
    target = writeQuestionCorrectionForm(target, { mutationId: "ui.reference", expectedRevision: target.revision, formId: "C08",
      upserts: [{ recordKind: "Reference", value: { ...fixture.pkg.references[0]!, revision: 2, reason: "UI合成纠错后的材料范围说明" } }], removeRowIds: [] }, fixture.pkg).target;
    target = writeQuestionCorrectionMetadata(target, { mutationId: "ui.metadata", expectedRevision: target.revision,
      patch: { changedRefs: [fixture.pkg.references[0]!.id], updatedRefs: [fixture.pkg.references[0]!.id], unchangedProofs: [] } }, fixture.pkg).target;
    target = sealQuestionTaskTarget(target, { mutationId: "ui.seal", expectedRevision: target.revision, completionLevel: "complete" }, fixture.pkg).target;
    await registry.save(entry, loaded, { ...loaded.document, target });
    await current.commitTaskOwner(owner => bindReaderExecution(owner, entry.requestRef, "ui.injected.execution"));
    const result = await current.commitQuestionTaskTerminal(entry.requestRef, { reportRef: "ui.injected.report", executionRef: "ui.injected.execution", taskPortRef: "ui.injected.port",
      reportSha256: "a".repeat(64), finalRecordSha256: "b".repeat(64), status: "completed" }, target);
    if (!result.decision.activated) throw new Error("test.fixture_correction_not_accepted");
    current.navigate("questions");
  },
  async seedPendingTasks() {
    await controller().prepareQuestionTask(); await controller().prepareQuestionTask();
  },
  selectFixture: async (path: string, name: string) => { selected = { name, bytes: new Uint8Array(await (await fetch(path)).arrayBuffer()) }; },
  flush: () => controller().retrySave(),
  probeSource: async () => {
    try { return await createReaderHostPorts(scope.runtime).prepareSource({ signal: new AbortController().signal, progress: () => {} }); }
    catch (cause) { return { failure: cause instanceof Error ? `${cause.name}:${cause.message}\n${cause.stack}` : String(cause) }; }
  },
  metrics: () => ({ calls: [...calls], maxFileBytes, releases, activeWorkers, resourcePaths: [...resourceFiles.keys()] }),
  async transfer(next: string) {
    await synchronizeComponentProjectionHandoff(componentId, instanceId, 4_000, { reason: next === "full_page" ? "full_page_open" : "full_page_close", resourceDisposition: "transfer", executionDisposition: "continue" });
    root.unmount(); projection = next; root = createRoot(document.getElementById("app")!); mount();
  },
  async transferRetained(next: "full_page" | "window") {
    // A connected desktop Activity can retain its renderer effects across a full-page/media handoff.
    await runComponentProjectionTransition(componentId, instanceId, () => { projection = next; mount(); }, {
      reason: next === "full_page" ? "full_page_open" : "full_page_close", resourceDisposition: "transfer", executionDisposition: "continue",
    });
  },
  async switchInstance(next: string) {
    await synchronizeComponentProjectionHandoff(componentId, instanceId, 4_000, { reason: "projection_close", resourceDisposition: "retain_instance", executionDisposition: "suspend" });
    root.unmount(); instanceId = next; scope = createScope(next); root = createRoot(document.getElementById("app")!); mount();
  },
};
Object.assign(globalThis, { researchReaderHarness: harness });
