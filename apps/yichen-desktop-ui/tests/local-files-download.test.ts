import assert from "node:assert/strict";
import test from "node:test";
import type { LocalFileEntryView, SystemFilePickerRequest, SystemFilePickerSelection,
  WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView } from "../../../.tmp/yichen-contracts/index.js";
import { currentFileDownload, selectFileDownload } from "../src/modules/local-files/local-files-download.js";
import type { LocalFilesBrowseState } from "../src/modules/local-files/local-files-controller.js";
import { createWorkspaceTransferRuntime } from "../src/platform/workspace-transfer-runtime.js";

const operationId = "1".repeat(32);
const file: LocalFileEntryView = { entry_ref: "a".repeat(64), revision: "revision", display_name: "来源.txt",
  kind: "file", byte_length: 8, allowed_actions: ["download"] };
const folder: LocalFileEntryView = { entry_ref: "b".repeat(64), revision: "directory-revision", display_name: "目录",
  kind: "directory", byte_length: null, allowed_actions: ["list"] };
function browse(): LocalFilesBrowseState {
  return { roots: [], rootsAfter: null, navigationRoots: [], driveKey: null, locationKind: "directory", directory: folder, trail: [folder], phase: "idle", pageSize: 64,
    presentation: "list", enumerating: false, enumerationIssue: null,
    selectedRef: file.entry_ref, scrollTop: 0, supportedActions: [], resolvedRoot: null, notice: null, error: null, generation: 2,
    page: { directory_ref: folder.entry_ref, revision: "page", entries: [file], next_cursor: null } };
}
function task(): WorkspaceTransferTaskView {
  return { workspace_id: "source", receipt: null, task: {
    identity: { protocol_version: 1, source_id: "source", transfer_id: "actual-task", idempotency_key: operationId },
    category: "file", direction: "download", state: "admitted", total_bytes: 8, verified_bytes: 0, sent_bytes: 0,
    accepted_sequence: 1, revision: 1, display_name: null, owner: null, can_cancel: true, error: null,
  } };
}
function fixture(kind: "file" | "directory" = "file") {
  const events: string[] = [];
  const pickerRequests: SystemFilePickerRequest[] = [];
  const requests: WorkspaceTransferDownloadRequest[] = [];
  const released: ReadonlyArray<string>[] = [];
  let current = true;
  let decision = true;
  const selection: SystemFilePickerSelection = { request_id: operationId, status: "selected", selection_id: "selection",
    items: [{ item_ref: "original-native-picker-token", kind, display_name: "本机原文件.txt" }], expires_at_unix_ms: 1_000 };
  const port: Parameters<typeof selectFileDownload>[4] = {
    select: async request => { events.push("select"); pickerRequests.push(request); return selection; },
    release: async refs => { events.push("release"); released.push(refs); },
    isCurrent: () => current,
    confirmReplacement: async (sourceName, targetName) => {
      events.push("confirm"); assert.equal(sourceName, file.display_name); assert.equal(targetName, selection.items[0]?.display_name);
      return decision;
    },
    submit: async request => { events.push("submit"); requests.push(request); return task(); },
  };
  return { events, pickerRequests, requests, released, selection, port,
    current: (value: boolean) => { current = value; }, decision: (value: boolean) => { decision = value; } };
}

test("downloads preserve create-new Directory selection and omit the optional overwrite choice", async () => {
  const f = fixture("directory");
  const wire: Array<Readonly<{ tauri: string; protocol: string; request: unknown }>> = [];
  const runtime = createWorkspaceTransferRuntime(async <TRequest, TResponse>(tauri: string, protocol: string, request: TRequest): Promise<TResponse> => {
    wire.push({ tauri, protocol, request }); return task() as TResponse;
  });
  const result = await selectFileDownload("source", operationId, file, "create_new", { ...f.port, submit: request => runtime.download(request) });
  assert.deepEqual(result, task());
  assert.deepEqual(f.pickerRequests, [{ request_id: operationId, purpose: "local_files.download", mode: "directories",
    multiple: false, recursive: false, filters: [], title: "选择下载目标文件夹" }]);
  assert.deepEqual(wire, [{ tauri: "workspace_transfer_download", protocol: "workspace.transfer.download", request: {
    workspace_id: "source", operation_id: operationId, entry_ref: file.entry_ref, expected_revision: file.revision,
    expected_total_bytes: 8, destination_item_ref: "original-native-picker-token", name: file.display_name,
  } }]);
  assert.deepEqual(f.events, ["select", "release"]);
  assert.deepEqual(f.released, [["original-native-picker-token"]]);
});

test("downloads replace only the original File picker token and exact picked name after explicit confirmation", async () => {
  const f = fixture();
  f.selection.items[0]!.display_name = " 本机原文件 名称.txt";
  const wire: unknown[] = [];
  const runtime = createWorkspaceTransferRuntime(async <TRequest, TResponse>(_tauri: string, _protocol: string, request: TRequest): Promise<TResponse> => {
    f.events.push("submit"); wire.push(request); return task() as TResponse;
  });
  await selectFileDownload("source", operationId, file, "overwrite_existing", { ...f.port, submit: request => runtime.download(request) });
  assert.deepEqual(f.pickerRequests, [{ request_id: operationId, purpose: "local_files.download", mode: "files",
    multiple: false, recursive: false, filters: [], title: "选择要替换的本机文件" }]);
  assert.deepEqual(wire, [{ workspace_id: "source", operation_id: operationId, entry_ref: file.entry_ref,
    expected_revision: file.revision, expected_total_bytes: 8, destination_item_ref: "original-native-picker-token",
    name: " 本机原文件 名称.txt", destination_choice: "overwrite_existing" }]);
  assert.deepEqual(f.events, ["select", "confirm", "submit", "release"]);
  assert.equal(Object.keys(wire[0] as object).some(key => ["path", "target", "hash", "permission", "receipt_scope"].includes(key)), false);
});

test("downloads reject invalid selection and current source without admission; cancellation releases only display refs", async () => {
  const cancelled = fixture();
  cancelled.selection.status = "cancelled";
  cancelled.selection.items = [];
  assert.equal(await selectFileDownload("source", operationId, file, "overwrite_existing", cancelled.port), null);
  assert.deepEqual(cancelled.events, ["select"]);
  const refused = fixture();
  refused.decision(false);
  assert.equal(await selectFileDownload("source", operationId, file, "overwrite_existing", refused.port), null);
  assert.deepEqual(refused.events, ["select", "confirm", "release"]);
  for (const choice of ["create_new", "overwrite_existing"] as const) {
    const wrongKind = fixture(choice === "create_new" ? "file" : "directory");
    await assert.rejects(selectFileDownload("source", operationId, file, choice, wrongKind.port), /invalid_request/);
    assert.deepEqual(wrongKind.events, ["select", "release"]);
  }
  for (const name of ["../target.txt", "I:\\target.txt", ".", "..", "", "target\u0000.txt", "目".repeat(342)]) {
    const bad = fixture();
    bad.selection.items[0]!.display_name = name;
    await assert.rejects(selectFileDownload("source", operationId, file, "overwrite_existing", bad.port), /invalid_request/);
    assert.equal(bad.requests.length, 0);
    assert.deepEqual(bad.released, [["original-native-picker-token"]]);
  }
  for (const bad of ([folder, { ...file, allowed_actions: [] }, { ...file, byte_length: null }, { ...file, byte_length: -1 }] satisfies ReadonlyArray<LocalFileEntryView>)) {
    const f = fixture();
    assert.equal(await selectFileDownload("source", operationId, bad, "overwrite_existing", f.port), null);
    assert.deepEqual(f.events, []);
  }
  const state = browse();
  assert.equal(currentFileDownload(state, file), file);
  for (const invalid of ([{ ...state, phase: "directory" }, { ...state, error: new Error("unavailable") },
    { ...state, page: { ...state.page!, directory_ref: "other" } }, { ...state, page: { ...state.page!, entries: [] } }] satisfies ReadonlyArray<LocalFilesBrowseState>)) assert.equal(currentFileDownload(invalid, file), null);
  assert.equal(currentFileDownload(state, { ...file, revision: "old-revision" }), null);
  assert.equal(currentFileDownload(state, { ...file, byte_length: 7 }), null);
});

test("downloads re-prove source after picker and confirmation so closing or navigation cannot retarget a pending choice", async () => {
  const latePicker = fixture();
  assert.equal(await selectFileDownload("source", operationId, file, "overwrite_existing", { ...latePicker.port,
    select: async request => { const result = await latePicker.port.select(request); latePicker.current(false); return result; } }), null);
  assert.deepEqual(latePicker.events, ["select", "release"]);
  const lateConfirm = fixture();
  assert.equal(await selectFileDownload("source", operationId, file, "overwrite_existing", { ...lateConfirm.port,
    confirmReplacement: async (sourceName, targetName) => {
      await lateConfirm.port.confirmReplacement(sourceName, targetName); lateConfirm.current(false); return true;
    } }), null);
  assert.deepEqual(lateConfirm.events, ["select", "confirm", "release"]);
  assert.equal(lateConfirm.requests.length, 0);
});

test("downloads keep a single original operation on an unknown submission and never reopen the picker or repost", async () => {
  const f = fixture();
  const unknown = new Error("transfer.effect_uncertain");
  await assert.rejects(selectFileDownload("source", operationId, file, "overwrite_existing", { ...f.port,
    submit: async request => { f.events.push("submit"); f.requests.push(request); throw unknown; },
    release: async refs => { await f.port.release(refs); throw new Error("release unavailable"); },
  }), cause => cause === unknown);
  assert.deepEqual(f.events, ["select", "confirm", "submit", "release"]);
  assert.equal(f.requests.length, 1);
  assert.equal(f.requests[0]?.operation_id, operationId);
  assert.equal(f.pickerRequests[0]?.request_id, operationId);
});

test("downloads leave accepted work with the original owner when display closes and release failure cannot change its result", async () => {
  const f = fixture();
  let resolveReceipt!: (value: WorkspaceTransferTaskView) => void;
  const receipt = new Promise<WorkspaceTransferTaskView>(resolve => { resolveReceipt = resolve; });
  let markSubmitted!: () => void;
  const submitted = new Promise<void>(resolve => { markSubmitted = resolve; });
  const running = selectFileDownload("source", operationId, file, "overwrite_existing", { ...f.port,
    submit: request => { f.events.push("submit"); f.requests.push(request); markSubmitted(); return receipt; },
    release: async refs => { await f.port.release(refs); throw new Error("release unavailable"); },
  });
  await submitted;
  f.current(false);
  const actual = task();
  resolveReceipt(actual);
  assert.equal(await running, actual);
  assert.deepEqual(f.events, ["select", "confirm", "submit", "release"]);
  assert.equal(f.requests.length, 1);
  assert.deepEqual(f.released, [["original-native-picker-token"]]);
});
