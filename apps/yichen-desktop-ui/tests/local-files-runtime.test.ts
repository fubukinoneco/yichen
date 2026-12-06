import assert from "node:assert/strict";
import test from "node:test";
import { createNativeLocalFilesRuntime, createRemoteLocalFilesRuntime } from "../src/platform/local-files-runtime.js";
import type { WorkspaceResourceRuntimePort } from "../src/platform/workspace-resource-runtime.js";
import type { LocalFileEffectReceipt, LocalFileEntryView, LocalFileRootView, LocalFileViewDirectory, WorkspaceRemoteResourceRequest } from "../../../.tmp/yichen-contracts/index.js";

const opaque = "a".repeat(64);
const operationId = "1".repeat(32);
const receipt: LocalFileEffectReceipt = { operation_id: operationId, state: "rejected", accepted_sequence: null,
  failure: "stale_reference", entry: null, recycle_id: null };
const directory: LocalFileEntryView = { entry_ref: "b".repeat(64), display_name: "当前目录", kind: "directory",
  revision: "r1", byte_length: null, allowed_actions: ["list", "move_rename"], mutation_actions: [] };
const boundRoot: LocalFileRootView = { root_id: "actual-bound-root", label: "本地卷", kind: "local_volume",
  security_generation: 7, availability: "available", entry_ref: null, supported_actions: ["list", "move_rename"] };

test("native signed display navigation has one typed local command and exact page binding, never a remote projection", async () => {
  const view = { view_ref: opaque, page_generation: 3 };
  const selector = "aa." + "b".repeat(64);
  let response: LocalFileViewDirectory = { view: { ...view, page_generation: 4 }, directory, resolved_root: boundRoot };
  const calls: Array<{ command: string; arguments_: Record<string, unknown> }> = [];
  const runtime = createNativeLocalFilesRuntime(async <T>(command: string, arguments_: Record<string, unknown>) => {
    calls.push({ command, arguments_ }); return response as T;
  });
  assert.deepEqual(await runtime.navigateDisplay!(view, selector), response);
  assert.deepEqual(calls, [{ command: "local_files_view_navigate_display", arguments_: { view, selector } }]);
  for (const invalid of ["", "unsigned", "AA." + "b".repeat(64), "aa." + "b".repeat(63), "a".repeat(8193)]) {
    const before: number = calls.length;
    await assert.rejects(runtime.navigateDisplay!(view, invalid), { code: "remote.response_binding_invalid" });
    assert.equal(calls.length, before);
  }
  for (const next of [{ ...view }, { ...view, page_generation: 5 }, { view_ref: "c".repeat(64), page_generation: 4 }]) {
    response = { ...response, view: next };
    await assert.rejects(runtime.navigateDisplay!(view, selector), { code: "remote.response_binding_invalid" });
  }
  const remote = createRemoteLocalFilesRuntime("remote-source", { invoke: async () => { throw new Error("must not invoke"); } });
  assert.equal(remote.navigateDisplay, undefined);
});

test("native qualification preserves selector order and accepts only capability-free denial or change", async () => {
  const selectors = ["aa." + "b".repeat(64), "cc." + "d".repeat(64)];
  const view = { view_ref: opaque, page_generation: 1 };
  const entry = { ...directory, display_selector: selectors[0]! };
  const qualification = { status: "qualified", observed_revision: opaque, entry };
  let response: unknown = [qualification, { status: "denied", display_selector: selectors[1] }];
  const runtime = createNativeLocalFilesRuntime(async <T>() => response as T);
  assert.deepEqual(await runtime.qualify!(view, selectors), response);
  response = [qualification, { status: "changed", display_selector: selectors[1] }];
  assert.deepEqual(await runtime.qualify!(view, selectors), response);
  for (const bad of [
    [{ status: "denied", display_selector: selectors[1] }, qualification],
    [qualification],
    [qualification, { status: "denied", display_selector: selectors[1], entry_ref: opaque }],
    [qualification, { status: "denied", display_selector: selectors[1], allowed_actions: ["list"] }],
    [qualification, { status: "changed", display_selector: selectors[0] }],
    [qualification, { status: "changed", display_selector: selectors[1], entry_ref: opaque }],
    [qualification, { status: "changed", display_selector: selectors[1], allowed_actions: ["download"] }],
    [qualification, { status: "unknown", display_selector: selectors[1] }],
    [{ status: "qualified", entry }, { status: "denied", display_selector: selectors[1] }],
    ...[null, "", "g".repeat(64), "A".repeat(64), "a".repeat(65)].map(observed_revision =>
      [{ ...qualification, observed_revision }, { status: "denied", display_selector: selectors[1] }]),
    [{ ...qualification, extra: true }, { status: "denied", display_selector: selectors[1] }],
    [entry, entry],
  ]) {
    response = bad;
    await assert.rejects(runtime.qualify!(view, selectors));
  }
});

test("native roots use the actual raw IPC and remain unchecked choices until explicit entry", async () => {
  const calls: Array<{ command: string; arguments_: Record<string, unknown> }> = [];
  const view = { view_ref: "a".repeat(64), page_generation: 1 };
  const runtime = createNativeLocalFilesRuntime(async <T>(command: string, arguments_: Record<string, unknown>) => {
    calls.push({ command, arguments_ });
    return (command === "local_files_view_open" ? view : command === "local_files_roots" ? [{
      root_id: "opaque-choice", label: "Local disk", availability: "unchecked", entry_ref: null,
      security_generation: 0, kind: "local_volume", supported_actions: ["list"],
    }] : { entry_ref: "b".repeat(64), display_name: "Local disk", kind: "directory", revision: "r1",
      byte_length: null, allowed_actions: ["list"] }) as T;
  });
  const opened = await runtime.open();
  const roots = await runtime.roots(opened, null);
  assert.deepEqual(calls.map(call => call.command), ["local_files_view_open", "local_files_roots"]);
  assert.equal(roots.roots[0]?.availability, "unchecked");
  assert.deepEqual(roots.roots[0]?.supportedActions, ["list"]);
  assert.equal(roots.roots[0]?.kind, "local_volume");
  await runtime.enter(opened, roots.roots[0]!);
  assert.deepEqual(calls[2], { command: "local_files_enter_root", arguments_: { view, rootId: "opaque-choice" } });
});

test("remote browse failure stays on the requested authenticated resource source", async () => {
  const requests: unknown[] = [];
  const resource = { invoke: async (request: unknown) => {
    requests.push(request);
    throw new Error("source unavailable");
  } } as WorkspaceResourceRuntimePort;
  const runtime = createRemoteLocalFilesRuntime("remote-source", resource);
  await assert.rejects(runtime.open(), /source unavailable/);
  assert.deepEqual(requests, [{ workspace_id: "remote-source", content_id: "server.local_files", operation: "local_files.view.open",
    effect: "read_only", idempotency_key: null, arguments: { include_receipt_scope: true } }]);
  assert.equal(runtime.source, "remote");
});

test("remote actions capture only the validated opt-in receipt scope and keep the original operation wire", async () => {
  const requests: WorkspaceRemoteResourceRequest[] = [];
  let response: unknown = receipt;
  const resource: WorkspaceResourceRuntimePort = { invoke: async request => {
    requests.push(request);
    return { content_id: request.content_id, operation: request.operation,
      data: request.operation === "local_files.view.open" ? { view: { view_ref: opaque, page_generation: 1 }, receipt_scope: opaque } : response };
  } };
  const runtime = createRemoteLocalFilesRuntime("authenticated-source", resource);
  assert.equal(runtime.actions?.(), null);
  await runtime.open();
  const actions = runtime.actions?.();
  assert.notEqual(actions, null);
  assert.equal(actions?.contextKey, JSON.stringify(["remote", opaque]));
  await runtime.open();
  assert.equal(runtime.actions?.(), actions);
  const mutation = { kind: "mkdir" as const, parent_ref: directory.entry_ref, name: "新文件夹" };
  assert.deepEqual(await actions!.mutate({ operation_id: operationId, mutation }), receipt);
  response = null;
  assert.equal(await actions!.lookup(operationId), null);
  assert.deepEqual(requests.map(request => [request.operation, request.effect, request.idempotency_key, request.arguments]), [
    ["local_files.view.open", "read_only", null, { include_receipt_scope: true }],
    ["local_files.view.open", "read_only", null, { include_receipt_scope: true }],
    ["local_files.mutate", "mutation", operationId, { operation_id: operationId, mutation, receipt_scope: opaque }],
    ["local_files.lookup_effect", "read_only", null, { operation_id: operationId, receipt_scope: opaque }],
  ]);
  for (const invalid of [{ ...receipt, operation_id: "2".repeat(32) }, { ...receipt, entry: directory }, { ...receipt, recycle_id: "private" }]) {
    response = invalid;
    await assert.rejects(actions!.lookup(operationId), { code: "local_files.response_binding_invalid" });
  }
  assert.equal(requests.filter(request => request.effect === "mutation").length, 1);
});

test("remote receipt scope changes never retarget a captured port or infer an unexecuted operation", async () => {
  let currentScope = opaque;
  const requests: WorkspaceRemoteResourceRequest[] = [];
  const resource: WorkspaceResourceRuntimePort = { invoke: async request => {
    requests.push(request);
    if (request.operation !== "local_files.view.open" && request.operation !== "local_files.view.close" &&
      (request.arguments as { receipt_scope: string }).receipt_scope !== currentScope) throw new Error("remote.request_context_changed");
    return { content_id: request.content_id, operation: request.operation, data: request.operation === "local_files.view.open"
      ? { view: { view_ref: currentScope, page_generation: 1 }, receipt_scope: currentScope }
      : request.operation === "local_files.view.close" ? { closed: true } : receipt };
  } };
  const runtime = createRemoteLocalFilesRuntime("authenticated-source", resource);
  await runtime.open();
  const original = runtime.actions!()!;
  currentScope = "c".repeat(64);
  await assert.rejects(runtime.open(), { code: "remote.request_context_changed" });
  assert.equal(runtime.actions!(), original);
  await assert.rejects(original.lookup(operationId), /request_context_changed/);
  currentScope = opaque;
  assert.deepEqual(await original.lookup(operationId), receipt);
  assert.equal(requests.filter(request => request.operation === "local_files.mutate").length, 0);
  assert.deepEqual(requests.filter(request => request.operation === "local_files.lookup_effect").map(request => request.arguments),
    [{ operation_id: operationId, receipt_scope: opaque }, { operation_id: operationId, receipt_scope: opaque }]);
  for (const data of [{ view_ref: opaque, page_generation: 1 }, { view: { view_ref: opaque, page_generation: 1 }, receipt_scope: "A".repeat(64) }]) {
    const invalid = createRemoteLocalFilesRuntime("authenticated-source", { invoke: async request => ({ content_id: request.content_id,
      operation: request.operation, data }) });
    await assert.rejects(invalid.open(), { code: "remote.response_binding_invalid" });
    assert.equal(invalid.actions!(), null);
  }
});

test("native fork accepts only a new view and keeps resolved roots distinct from unchecked choices", async () => {
  const original = { view_ref: opaque, page_generation: 4 };
  let result: LocalFileViewDirectory = { view: { view_ref: "c".repeat(64), page_generation: 1 }, directory, resolved_root: boundRoot };
  const calls: Array<{ command: string; arguments_: Record<string, unknown> }> = [];
  const runtime = createNativeLocalFilesRuntime(async <T>(command: string, arguments_: Record<string, unknown>) => {
    calls.push({ command, arguments_ });
    return result as T;
  });
  assert.deepEqual(await runtime.fork!(original), result);
  assert.deepEqual(calls[0], { command: "local_files_view_fork", arguments_: { view: original } });
  for (const view of [{ ...original, page_generation: 5 }, { view_ref: "c".repeat(64), page_generation: 2 }]) {
    result = { ...result, view };
    await assert.rejects(runtime.fork!(original), { code: "remote.response_binding_invalid" });
  }
  result = { ...result, view: { view_ref: "c".repeat(64), page_generation: 1 }, resolved_root: { ...boundRoot, entry_ref: "wrong-current-directory" } };
  await assert.rejects(runtime.fork!(original), { code: "remote.response_binding_invalid" });
  assert.equal(calls.some(call => call.command === "local_files_enter_root" || call.command === "local_files_roots"), false);
});

test("remote fork creates a fresh independent view instead of advancing the original lease", async () => {
  const original = { view_ref: opaque, page_generation: 4 };
  let result: LocalFileViewDirectory = { view: { view_ref: "c".repeat(64), page_generation: 1 }, directory, resolved_root: boundRoot };
  const requests: WorkspaceRemoteResourceRequest[] = [];
  const runtime = createRemoteLocalFilesRuntime("authenticated-source", { invoke: async request => {
    requests.push(request);
    return { content_id: request.content_id, operation: request.operation, data: result };
  } });
  assert.deepEqual(await runtime.fork!(original), result);
  assert.deepEqual(requests[0], { workspace_id: "authenticated-source", content_id: "server.local_files", operation: "local_files.view.fork",
    effect: "read_only", idempotency_key: null, arguments: { view: original } });
  for (const view of [{ ...original, page_generation: 5 }, { view_ref: "c".repeat(64), page_generation: 2 }]) {
    result = { ...result, view };
    await assert.rejects(runtime.fork!(original), { code: "remote.response_binding_invalid" });
  }
  result = { ...result, view: { view_ref: "c".repeat(64), page_generation: 1 }, resolved_root: { ...boundRoot, entry_ref: "wrong-directory" } };
  await assert.rejects(runtime.fork!(original), { code: "remote.response_binding_invalid" });
});

test("browse validation preserves unknown mutation support and accepts only current directory root metadata", async () => {
  const request = { directory_ref: directory.entry_ref, cursor: null, page_size: 64 };
  let result = { directory_ref: directory.entry_ref, revision: "page-r1", entries: [directory], next_cursor: null, resolved_root: boundRoot };
  const runtime = createNativeLocalFilesRuntime(async <T>() => result as T);
  const view = { view_ref: opaque, page_generation: 1 };
  assert.equal((await runtime.list(view, request)).resolved_root?.root_id, "actual-bound-root");
  assert.deepEqual((await runtime.list(view, request)).entries[0]?.mutation_actions, []);
  const { mutation_actions: _mask, ...legacy } = directory;
  result = { ...result, entries: [legacy] };
  assert.equal((await runtime.list(view, request)).entries[0]?.mutation_actions, undefined);
  result = { ...result, entries: [{ ...directory, mutation_actions: ["download"] }] };
  await assert.rejects(runtime.list(view, request), { code: "remote.response_binding_invalid" });
  result = { ...result, entries: [directory], resolved_root: { ...boundRoot, entry_ref: "unrelated-ref" } };
  await assert.rejects(runtime.list(view, request), { code: "remote.response_binding_invalid" });
  result = { ...result, resolved_root: { ...boundRoot, kind: "logical_drive" } };
  await assert.rejects(runtime.list(view, request), { code: "remote.response_binding_invalid" });
});

test("window identity, family home reset and shortcut native operations use only declared opaque capabilities", async () => {
  const calls: Array<{ command: string; arguments_: Record<string, unknown> }> = [];
  const view = { view_ref: opaque, page_generation: 2 };
  const saved = { shortcut_id: "c".repeat(64), display_name: "Saved" };
  const request = { operation_id: operationId, directory_ref: directory.entry_ref, expected_revision: directory.revision, display_name: "Saved" };
  let home = { ...view, page_generation: 6 };
  const runtime = createNativeLocalFilesRuntime(async <T>(command: string, arguments_: Record<string, unknown>) => {
    calls.push({ command, arguments_ });
    return (command === "local_files_view_open" ? view : command === "local_files_view_home" ? home :
      command === "local_files_shortcuts" ? [saved] : command === "local_files_shortcut_save" ? saved :
      command === "local_files_shortcut_open" ? { view: { ...view, page_generation: 3 }, directory } : undefined) as T;
  });
  assert.deepEqual(await runtime.open("window-id"), view);
  assert.deepEqual(await runtime.home!(view), home);
  assert.deepEqual(await runtime.shortcuts!(), [saved]);
  assert.deepEqual(await runtime.saveShortcut!(view, request), saved);
  await runtime.openShortcut!(view, saved.shortcut_id);
  await runtime.deleteShortcut!({ operation_id: operationId, shortcut_id: saved.shortcut_id });
  await runtime.closeWindow!("window-id");
  assert.deepEqual(calls.map(call => call.command), ["local_files_view_open", "local_files_view_home", "local_files_shortcuts",
    "local_files_shortcut_save", "local_files_shortcut_open", "local_files_shortcut_delete", "local_files_window_close"]);
  assert.deepEqual(calls[0]?.arguments_, { windowKey: "window-id" });
  assert.deepEqual(calls[3]?.arguments_, { view, request });
  home = { ...view, view_ref: "d".repeat(64), page_generation: 6 };
  await assert.rejects(runtime.home!(view), { code: "remote.response_binding_invalid" });
  home = view;
  await assert.rejects(runtime.home!(view), { code: "remote.response_binding_invalid" });
});

test("remote shortcuts keep authenticated source and original mutation identity, and list never opens a file view", async () => {
  const requests: WorkspaceRemoteResourceRequest[] = [];
  const view = { view_ref: opaque, page_generation: 1 };
  const saved = { shortcut_id: "c".repeat(64), display_name: "Saved" };
  let list: unknown = [saved];
  const resource: WorkspaceResourceRuntimePort = { invoke: async request => {
    requests.push(request);
    const data = request.operation === "local_files.shortcuts.list" ? list : request.operation === "local_files.shortcuts.save" ? saved :
      request.operation === "local_files.shortcuts.delete" ? { deleted: true } :
      { view, receipt_scope: opaque };
    return { content_id: request.content_id, operation: request.operation, data };
  } };
  const runtime = createRemoteLocalFilesRuntime("source-A", resource);
  await runtime.shortcuts!();
  assert.equal(requests.some(request => request.operation.includes("view.open")), false);
  await runtime.open("same-window-id");
  const request = { operation_id: operationId, directory_ref: directory.entry_ref, expected_revision: directory.revision, display_name: "Saved" };
  await runtime.saveShortcut!(view, request);
  await runtime.deleteShortcut!({ operation_id: operationId, shortcut_id: saved.shortcut_id });
  assert.ok(requests.every(request => request.workspace_id === "source-A" && request.content_id === "server.local_files"));
  assert.deepEqual(requests[1]?.arguments, { include_receipt_scope: true, window_key: "same-window-id" });
  assert.deepEqual(requests.filter(request => request.effect === "mutation").map(request => [request.operation, request.idempotency_key]),
    [["local_files.shortcuts.save", operationId], ["local_files.shortcuts.delete", operationId]]);
  for (const invalid of [Array.from({ length: 6 }, () => saved), [saved, saved], [{ ...saved, shortcut_id: "raw-path" }]]) {
    list = invalid;
    await assert.rejects(runtime.shortcuts!(), { code: "remote.response_binding_invalid" });
  }
});

test("remote window close uses the durable native channel, accepts only real release or persisted pending acknowledgement", async () => {
  const calls: Array<{ command: string; arguments_: Record<string, unknown> }> = [];
  let acknowledgement: unknown = { closed: false, pending: true };
  const resource: WorkspaceResourceRuntimePort = { invoke: async () => { assert.fail("no remote RPC or source fallback"); } };
  const runtime = createRemoteLocalFilesRuntime("original-source", resource,
    async <T>(command: string, arguments_: Record<string, unknown>) => {
      calls.push({ command, arguments_ });
      return acknowledgement as T;
    });
  assert.deepEqual(await runtime.closeWindow!("same-window"), { closed: false, pending: true });
  acknowledgement = { closed: true, pending: false };
  assert.deepEqual(await runtime.closeWindow!("same-window"), { closed: true, pending: false });
  assert.deepEqual(calls, Array.from({ length: 2 }, () => ({ command: "workspace_local_files_window_close",
    arguments_: { workspaceId: "original-source", windowKey: "same-window" } })));
  for (const invalid of [null, {}, { closed: false, pending: false }, { closed: true }, { closed: false, pending: "true" }]) {
    acknowledgement = invalid;
    await assert.rejects(runtime.closeWindow!("same-window"), { code: "remote.response_binding_invalid" });
  }
  const unavailable = createRemoteLocalFilesRuntime("original-source", resource, async () => { throw new Error("pending write failed"); });
  await assert.rejects(unavailable.closeWindow!("same-window"), /pending write failed/);
});
