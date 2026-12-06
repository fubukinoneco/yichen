import assert from "node:assert/strict";
import test from "node:test";
import type { LocalFileEffectReceipt, LocalFileEntryView, LocalFileMutationRequest, TransferTaskStatus } from "../../../.tmp/yichen-contracts/index.js";
import { LocalFilesActionsController, fileNameValid, prepareFileAction } from "../src/modules/local-files/local-files-actions-controller.js";
import type { LocalFilesBrowseState } from "../src/modules/local-files/local-files-controller.js";
import { LocalFilesPendingReferences, type LocalFileReferenceStorage } from "../src/modules/local-files/local-files-pending-reference.js";
import { checkedFileSubmission, createNativeLocalFilesActionsRuntime, type LocalFilesActionsPort } from "../src/platform/local-files-actions-runtime.js";
import { LocalFilesCutReference, scopedLocalFilesCutReference, type LocalFilesCutSelection } from "../src/modules/local-files/local-files-cut-reference.js";
import { fileEffectText } from "../src/modules/local-files/local-files-presentation.js";
import { createNativeLocalFilesRuntime } from "../src/platform/local-files-runtime.js";

const op = "1".repeat(32);
const nextOp = "2".repeat(32);
const root = "a".repeat(64);
const file = "b".repeat(64);
const folder: LocalFileEntryView = { entry_ref: root, display_name: "资料", kind: "directory", revision: "parent-v1",
  byte_length: null, allowed_actions: ["list", "create_file", "mkdir", "move_rename"], mutation_actions: ["create_file", "mkdir"] };
const item: LocalFileEntryView = { entry_ref: file, display_name: "说明.txt", kind: "file", revision: "file-v1",
  byte_length: 5, allowed_actions: ["delete", "move_rename", "download"], mutation_actions: ["delete", "move_rename"] };
function browse(): LocalFilesBrowseState {
  return { roots: [], rootsAfter: null, navigationRoots: [], driveKey: null, locationKind: "directory", directory: folder, trail: [folder], phase: "idle", pageSize: 64,
    presentation: "list", enumerating: false, enumerationIssue: null,
    selectedRef: file, scrollTop: 0, supportedActions: ["list", "create_file", "mkdir", "delete", "move_rename"], resolvedRoot: null, notice: null, error: null, generation: 2,
    page: { directory_ref: root, revision: "page-v1", entries: [item], next_cursor: null } };
}
const effect = (state: LocalFileEffectReceipt["state"] = "applied", operation_id = op): LocalFileEffectReceipt => ({
  operation_id, state, accepted_sequence: 1, failure: state === "rejected" || state === "restored" || state === "partial" ? "conflict" : null,
  entry: null, recycle_id: null,
});
function storage() {
  let raw: string | null = null;
  let fail = false;
  const port: LocalFileReferenceStorage = { read: () => raw, write: value => {
    if (fail) throw new Error("storage full");
    raw = value;
  } };
  return { port, raw: () => raw, fail: (value: boolean) => { fail = value; } };
}

test("file intents use only current visible refs, action grants, revisions and entity mutation support", async () => {
  assert.deepEqual(prepareFileAction(browse(), { kind: "mkdir", name: "新文件夹" }), { kind: "mkdir", parent_ref: root, name: "新文件夹" });
  assert.deepEqual(prepareFileAction(browse(), { kind: "rename", entryRef: file, name: "新名.txt" }), {
    kind: "move_rename", source_ref: file, expected_revision: "file-v1", parent_ref: root, name: "新名.txt",
  });
  assert.deepEqual(prepareFileAction(browse(), { kind: "delete", entryRef: file }), { kind: "delete", entry_ref: file, expected_revision: "file-v1" });
  assert.equal(prepareFileAction(browse(), { kind: "delete", entryRef: "unseen" }), null);
  assert.equal(prepareFileAction({ ...browse(), phase: "page" }, { kind: "delete", entryRef: file }), null);
  assert.equal(prepareFileAction({ ...browse(), page: { ...browse().page!, directory_ref: "old-directory" } }, { kind: "delete", entryRef: file }), null);
  assert.notEqual(prepareFileAction({ ...browse(), supportedActions: [] }, { kind: "mkdir", name: "new" }), null);
  const { mutation_actions: _parentMask, ...legacyParent } = folder;
  const { mutation_actions: _entryMask, ...legacyEntry } = item;
  for (const [parent, entry] of [[legacyParent, legacyEntry],
    [{ ...folder, mutation_actions: [] }, { ...item, mutation_actions: [] }]] satisfies ReadonlyArray<readonly [LocalFileEntryView, LocalFileEntryView]>) {
    assert.equal(prepareFileAction({ ...browse(), directory: parent }, { kind: "mkdir", name: "new" }), null);
    const unsupported = { ...browse(), page: { ...browse().page!, entries: [entry] } };
    assert.equal(prepareFileAction(unsupported, { kind: "rename", entryRef: file, name: "new.txt" }), null);
    assert.equal(prepareFileAction(unsupported, { kind: "delete", entryRef: file }), null);
  }
  // Deliberately malformed IPC data passes through the production parser, not a DTO fixture cast.
  const rawParent: unknown = { ...folder, mutation_actions: null };
  const rawPage: unknown = { ...browse().page!, entries: [{ ...item, mutation_actions: null }] };
  const browseRuntime = createNativeLocalFilesRuntime(async <T>(command: string): Promise<T> => {
    const response: unknown = command === "local_files_enter_root" ? rawParent :
      command === "local_files_list" ? rawPage : assert.fail(`unexpected command: ${command}`);
    return response as T;
  });
  const view = { view_ref: "c".repeat(64), page_generation: 1 };
  const unsupported = { ...browse(), directory: await browseRuntime.enter(view, {
    key: "root-choice", displayName: "卷", availability: "available", selector: "root-choice" }),
    page: await browseRuntime.list(view, { directory_ref: root, cursor: null, page_size: 64 }) };
  assert.equal(prepareFileAction(unsupported, { kind: "mkdir", name: "new" }), null);
  assert.equal(prepareFileAction(unsupported, { kind: "rename", entryRef: file, name: "new.txt" }), null);
  assert.equal(prepareFileAction(unsupported, { kind: "delete", entryRef: file }), null);
  assert.equal(prepareFileAction({ ...browse(), directory: { ...folder, allowed_actions: ["list", "create_file", "mkdir"] } },
    { kind: "rename", entryRef: file, name: "new.txt" }), null);
  assert.deepEqual(prepareFileAction({ ...browse(), directory: { ...folder, display_name: "本地卷", revision: "volume-root" } },
    { kind: "rename", entryRef: file, name: "根目录文件.txt" }), { kind: "move_rename", source_ref: file,
    expected_revision: "file-v1", parent_ref: root, name: "根目录文件.txt" });
  assert.equal(prepareFileAction({ ...browse(), error: new Error("local_files.denied") }, { kind: "delete", entryRef: file }), null);
  assert.equal(prepareFileAction({ ...browse(), directory: { ...folder, allowed_actions: ["list"] } }, { kind: "create_file", name: "new" }), null);
  assert.equal(prepareFileAction(browse(), { kind: "rename", entryRef: file, name: item.display_name }), null);
  for (const name of ["", " ", ".", "..", "a/b", "a\\b", "a\u0000b"]) assert.equal(fileNameValid(name), false, name);
  assert.equal(fileNameValid("普通 中文.txt"), true);
});

test("admission is single flight; unknown and NotFound recover only the same operation", async () => {
  let settle!: (receipt: LocalFileEffectReceipt) => void;
  const mutations: LocalFileMutationRequest[] = [];
  const queries: string[] = [];
  let result: LocalFileEffectReceipt | null = null;
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: request => {
    mutations.push(request);
    return new Promise(resolve => { settle = resolve; });
  }, lookup: async operationId => { queries.push(operationId); return result; } };
  const controller = new LocalFilesActionsController(runtime, () => op);
  const sending = controller.submit(browse(), { kind: "delete", entryRef: file });
  assert.equal(controller.snapshot().pending?.operationId, op);
  assert.equal(await controller.submit(browse(), { kind: "delete", entryRef: file }), false);
  settle(effect("reconcile_required"));
  assert.equal(await sending, false);
  assert.equal(await controller.recover(), false);
  assert.equal(controller.snapshot().pending?.operationId, op);
  assert.equal(await controller.submit(browse(), { kind: "mkdir", name: "new" }), false);
  result = effect("applied");
  assert.equal(await controller.recover(), true);
  assert.equal(controller.snapshot().pending, null);
  assert.equal(mutations.length, 1);
  assert.deepEqual(queries, [op, op]);
});

test("an authoritative original terminal rejection permits the next valid action without querying NotFound", async () => {
  const backing = storage();
  const requests: LocalFileMutationRequest[] = [];
  const ids = [op, nextOp];
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: async request => {
    requests.push(request);
    return requests.length === 1 ? { ...effect("rejected", request.operation_id), accepted_sequence: null, failure: "stale_reference" }
      : effect("applied", request.operation_id);
  }, lookup: async () => { throw new Error("must not infer rejection from NotFound"); } };
  const controller = new LocalFilesActionsController(runtime, () => ids.shift()!, new LocalFilesPendingReferences(backing.port), "source");
  assert.equal(await controller.submit(browse(), { kind: "delete", entryRef: file }), false);
  assert.equal(controller.snapshot().pending, null);
  assert.equal(controller.snapshot().receipt?.failure, "stale_reference");
  assert.equal(await controller.submit(browse(), { kind: "mkdir", name: "有效新文件夹" }), true);
  assert.deepEqual(requests.map(request => request.operation_id), [op, nextOp]);
  assert.equal(backing.raw(), "[]");
});

test("a known partial effect is incomplete terminal metadata and never authorizes replay", async () => {
  const backing = storage();
  const requests: LocalFileMutationRequest[] = [];
  const queries: string[] = [];
  const ids = [op, nextOp];
  let result = effect("partial");
  const runtime = createNativeLocalFilesActionsRuntime(async <T>(command: string, args: Record<string, unknown>): Promise<T> => {
    if (command === "local_files_mutate") {
      const request = args.request as LocalFileMutationRequest;
      requests.push(request);
      return (requests.length === 1 ? effect("reconcile_required", request.operation_id) : effect("applied", request.operation_id)) as T;
    }
    assert.equal(command, "local_files_lookup_effect");
    queries.push(String(args.operationId));
    return result as T;
  });
  const controller = new LocalFilesActionsController(runtime, () => ids.shift()!, new LocalFilesPendingReferences(backing.port), "source");
  assert.equal(await controller.submit(browse(), { kind: "rename", entryRef: file, name: "目标.txt" }), false);
  backing.fail(true);
  assert.equal(await controller.recover(), false);
  assert.equal(controller.snapshot().receipt?.state, "partial");
  assert.match(fileEffectText(controller.snapshot().receipt!), /未全部完成/);
  assert.match(fileEffectText(controller.snapshot().receipt!), /源仍保留/);
  assert.equal(controller.snapshot().pending?.operationId, op);
  assert.equal(await controller.submit(browse(), { kind: "mkdir", name: "another" }), false);
  result = effect("prepared");
  backing.fail(false);
  assert.equal(await controller.recover(), false);
  assert.equal(controller.snapshot().receipt?.state, "partial");
  assert.equal(controller.snapshot().pending, null);
  assert.equal(await controller.submit(browse(), { kind: "mkdir", name: "another" }), true);
  assert.deepEqual(requests.map(request => request.operation_id), [op, nextOp]);
  assert.deepEqual(queries, [op, op]);
  assert.equal(backing.raw(), "[]");
});

test("closing observers and recreating a source retains only bounded recovery metadata, never a mutation payload", async () => {
  const backing = storage();
  const references = new LocalFilesPendingReferences(backing.port);
  let sends = 0;
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: async () => {
    sends++;
    const retained = JSON.parse(backing.raw()!);
    assert.deepEqual(retained, [{ scope: "native:person:source", operationId: op, label: "创建文件夹" }]);
    throw new Error("local_files.effect_uncertain");
  }, lookup: async id => effect("applied", id) };
  const original = new LocalFilesActionsController(runtime, () => op, references, "native:person:source");
  const unsubscribe = original.subscribe(() => {});
  await original.submit(browse(), { kind: "mkdir", name: "not-persisted-name" });
  unsubscribe();
  const reopened = new LocalFilesActionsController(runtime, () => nextOp, new LocalFilesPendingReferences(backing.port), "native:person:source");
  const another = new LocalFilesActionsController(runtime, () => nextOp, new LocalFilesPendingReferences(backing.port), "native:another:source");
  assert.equal(reopened.snapshot().pending?.operationId, op);
  assert.equal(another.snapshot().pending, null);
  assert.equal(await reopened.recover(), true);
  assert.equal(sends, 1);
  assert.equal(backing.raw(), "[]");
});

test("a full or unavailable reference store admits no effect and drops no unconfirmed operation", async () => {
  const backing = storage();
  const references = new LocalFilesPendingReferences(backing.port);
  for (let index = 0; index < 32; index++) references.retain({ scope: `source-${index}`, operationId: op, label: "创建文件" });
  const full = backing.raw();
  assert.throws(() => references.retain({ scope: "source-33", operationId: nextOp, label: "创建文件" }), /recovery_reference_full/);
  assert.equal(backing.raw(), full);
  references.finish("source-0", op);
  backing.fail(true);
  let sends = 0;
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: async () => { sends++; return effect(); }, lookup: async () => null };
  const controller = new LocalFilesActionsController(runtime, () => op, references, "source-new");
  assert.equal(await controller.submit(browse(), { kind: "mkdir", name: "new" }), false);
  assert.equal(sends, 0);
  assert.equal(references.get("source-new"), null);
  assert.throws(() => new LocalFilesPendingReferences({ read: () => "[{\"path\":\"bad\"}]", write: () => {} }), /recovery_reference_invalid/);
});

test("confirmed effects cannot be replayed when clearing the display reference fails", async () => {
  const backing = storage();
  const references = new LocalFilesPendingReferences(backing.port);
  references.retain({ scope: "source", operationId: op, label: "创建文件" });
  let sends = 0;
  let result = effect();
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: async () => { sends++; return effect(); }, lookup: async () => result };
  const controller = new LocalFilesActionsController(runtime, () => nextOp, references, "source");
  backing.fail(true);
  assert.equal(await controller.recover(), true);
  assert.equal(controller.snapshot().receipt?.state, "applied");
  assert.equal(controller.snapshot().pending?.operationId, op);
  assert.equal(await controller.submit(browse(), { kind: "create_file", name: "new" }), false);
  result = effect("prepared");
  backing.fail(false);
  await controller.recover();
  assert.equal(controller.snapshot().pending, null);
  assert.equal(controller.snapshot().receipt?.state, "applied");
  assert.equal(sends, 0);
});

test("native adapters use registered owner commands and reject wrong receipt or fabricated directory anchors", async () => {
  const calls: Array<{ command: string; args: Record<string, unknown> }> = [];
  const target = { root_id: "root-id", root_security_generation: 1, definition_version: 1,
    directory_anchor: `loc:${"c".repeat(64)}:0000000000000001`, display_name: "资料" };
  const runtime = createNativeLocalFilesActionsRuntime(async <T>(command: string, args: Record<string, unknown>) => {
    calls.push({ command, args });
    return (command.includes("directory_binding") ? { effect: effect(), catalog_state: "confirmed", target } : effect()) as T;
  });
  await runtime.mutate({ operation_id: op, mutation: { kind: "mkdir", parent_ref: root, name: "new" } });
  await runtime.lookup(op);
  assert.equal((await runtime.bindDirectory({ operation_id: op, directory_ref: root, expected_revision: "parent-v1", display_name: "资料" })).target?.directory_anchor, target.directory_anchor);
  await runtime.lookupDirectoryBinding(op);
  assert.deepEqual(calls.map(call => call.command), ["local_files_mutate", "local_files_lookup_effect", "local_files_register_directory_binding", "local_files_lookup_directory_binding"]);
  assert.deepEqual(calls[1]?.args, { operationId: op });
  const wrong = createNativeLocalFilesActionsRuntime(async <T>() => effect("applied", nextOp) as T);
  await assert.rejects(wrong.lookup(op), { code: "local_files.response_binding_invalid" });
  const fabricated = createNativeLocalFilesActionsRuntime(async <T>() => ({ effect: effect(), catalog_state: "confirmed",
    target: { ...target, directory_anchor: "c".repeat(64) } }) as T);
  await assert.rejects(fabricated.bindDirectory({ operation_id: op, directory_ref: root, expected_revision: "v", display_name: "资料" }),
    { code: "local_files.response_binding_invalid" });
  for (const revision of ["0000000000000000", "8000000000000000"]) {
    const invalidAnchor = createNativeLocalFilesActionsRuntime(async <T>() => ({ effect: effect(), catalog_state: "confirmed",
      target: { ...target, directory_anchor: `loc:${"c".repeat(64)}:${revision}` } }) as T);
    await assert.rejects(invalidAnchor.bindDirectory({ operation_id: op, directory_ref: root, expected_revision: "v", display_name: "资料" }),
      { code: "local_files.response_binding_invalid" });
  }
});

test("cut display references share only their true source scope and release on replacement or owning-window close", () => {
  const reference = new LocalFilesCutReference();
  const releases: string[] = [];
  const firstOwner = {};
  const secondOwner = {};
  const selection = (owner: object, name: string): LocalFilesCutSelection => ({ owner,
    view: { view_ref: name, page_generation: 1 }, entry: item, directory: folder,
    root: { root_id: root, security_generation: 1, label: "本地卷", kind: "local_volume", availability: "available",
      entry_ref: null, supported_actions: ["move_rename"] }, release: async () => { releases.push(name); } });
  const first = selection(firstOwner, "first");
  const second = selection(secondOwner, "second");
  reference.replace(first);
  reference.associate(first, op);
  reference.clearOwner(secondOwner);
  assert.equal(reference.snapshot(), first);
  reference.replace(second);
  reference.associate(second, nextOp);
  reference.finish(op);
  assert.equal(reference.snapshot(), second);
  assert.deepEqual(releases, ["first"]);
  reference.clear(first);
  reference.clearOwner(firstOwner);
  assert.equal(reference.snapshot(), second);
  reference.clearOwner(secondOwner);
  reference.clear(second);
  assert.deepEqual(releases, ["first", "second"]);
  assert.equal(reference.snapshot(), null);
  const native = scopedLocalFilesCutReference("native:person:workspace");
  assert.equal(scopedLocalFilesCutReference("native:person:workspace"), native);
  assert.notEqual(scopedLocalFilesCutReference("native:other:workspace"), native);
  assert.notEqual(scopedLocalFilesCutReference("native:person:other"), native);
});

test("paste uses the original held source and a current target parent grant, not a root move permission", async () => {
  const source: LocalFilesCutSelection = { owner: {}, view: { view_ref: "held-view", page_generation: 1 }, entry: item, directory: folder,
    root: { root_id: "bound-root", security_generation: 7, label: "Disk", kind: "local_volume", availability: "available",
      entry_ref: null, supported_actions: [] }, release: async () => {} };
  const target: LocalFilesBrowseState = { ...browse(), directory: { ...folder, entry_ref: "current-target", mutation_actions: [] },
    page: { ...browse().page!, directory_ref: "current-target" },
    resolvedRoot: { ...source.root, entry_ref: "current-target" } };
  const intent = { kind: "move" as const, source };
  assert.deepEqual(prepareFileAction(target, intent), { kind: "move_rename", source_ref: item.entry_ref,
    expected_revision: item.revision, parent_ref: "current-target", name: item.display_name });
  for (const state of [{ ...target, resolvedRoot: null },
    { ...target, resolvedRoot: { ...source.root, availability: "unavailable" as const } },
    { ...target, directory: { ...target.directory!, allowed_actions: ["list"] as LocalFileEntryView["allowed_actions"] } }]) {
    assert.equal(prepareFileAction(state, intent), null);
  }
  let sends = 0;
  const remote = new LocalFilesActionsController({ source: "remote", mutate: async () => { sends++; return effect(); }, lookup: async () => null }, () => op);
  assert.equal(await remote.submit(target, intent), true);
  assert.equal(sends, 1);
  const otherRoot = { ...target, resolvedRoot: { ...source.root, root_id: "other-bound-root", security_generation: 8 } };
  assert.notEqual(prepareFileAction(otherRoot, intent), null);
  const directorySource: LocalFilesCutSelection = { ...source, entry: { ...item, kind: "directory", byte_length: null,
    allowed_actions: ["move_rename"], mutation_actions: ["move_rename"] } };
  assert.notEqual(prepareFileAction(otherRoot, { kind: "move", source: directorySource }), null);
  assert.equal(prepareFileAction(otherRoot, { kind: "move", source: { ...directorySource,
    entry: { ...directorySource.entry, allowed_actions: ["list"] } } }), null);
  const requests: LocalFileMutationRequest[] = [];
  const native = new LocalFilesActionsController({ source: "native_owner", mutate: async request => {
    requests.push(request); return effect("reconcile_required", request.operation_id);
  }, lookup: async id => effect("rejected", id) }, () => op);
  assert.equal(await native.submit(target, intent), false);
  assert.equal(native.snapshot().pending?.operationId, op);
  assert.equal(await native.submit(target, intent), false);
  assert.equal(await native.recover(), false);
  assert.equal(native.snapshot().pending, null);
  assert.deepEqual(requests, [{ operation_id: op, mutation: { kind: "move_rename", source_ref: item.entry_ref,
    expected_revision: item.revision, parent_ref: "current-target", name: item.display_name } }]);
});

function acceptedMove(): TransferTaskStatus {
  return { identity: { protocol_version: 1, source_id: "source-workspace", transfer_id: "actual-canonical-task",
    idempotency_key: op }, category: "file", direction: "local_copy", state: "admitted", total_bytes: 5,
    verified_bytes: 0, sent_bytes: 0, accepted_sequence: 8, revision: 1, display_name: "body.bin",
    owner: null, can_cancel: false, error: null };
}

test("only actual canonical acceptance releases a Prepared display reference; closing observers does not resend", async () => {
  const backing = storage(); let sends = 0;
  const task = acceptedMove();
  const runtime: LocalFilesActionsPort = { source: "native_owner", mutate: async () => {
    sends++; return { ...effect("prepared"), accepted_transfer: task };
  }, lookup: async () => effect("prepared") };
  const controller = new LocalFilesActionsController(runtime, () => op, new LocalFilesPendingReferences(backing.port), "source");
  const close = controller.subscribe(() => {});
  assert.equal(await controller.submit(browse(), { kind: "rename", entryRef: file, name: "other.bin" }), true);
  close();
  assert.equal(controller.snapshot().receipt?.state, "prepared");
  assert.equal(controller.snapshot().receipt?.accepted_transfer, task);
  assert.equal(controller.snapshot().pending, null);
  assert.equal(backing.raw(), "[]");
  assert.equal(await controller.recover(), false);
  assert.equal(sends, 1);
  const unaccepted = new LocalFilesActionsController({ source: "native_owner", mutate: async () => effect("prepared"),
    lookup: async () => effect("prepared"), lookupAccepted: async () => null }, () => op);
  assert.equal(await unaccepted.submit(browse(), { kind: "rename", entryRef: file, name: "other.bin" }), false);
  assert.equal(await unaccepted.recover(), false);
  assert.equal(unaccepted.snapshot().pending?.operationId, op);
});

test("a lost Move submit ACK queries original receipt and original acceptance without a mutation retry", async () => {
  const backing = storage(); const calls: string[] = []; let acceptQueries = 0;
  const task = acceptedMove();
  const runtime: LocalFilesActionsPort = { source: "remote", mutate: async () => { calls.push("mutate"); throw new Error("lost ACK"); },
    lookup: async id => { calls.push(id); return effect("prepared", id); },
    lookupAccepted: async id => { assert.equal(id, op); acceptQueries++; return task; } };
  const controller = new LocalFilesActionsController(runtime, () => op, new LocalFilesPendingReferences(backing.port), "member-source");
  assert.equal(await controller.submit(browse(), { kind: "rename", entryRef: file, name: "other.bin" }), false);
  backing.fail(true);
  assert.equal(await controller.recover(), true);
  assert.equal(controller.snapshot().pending?.operationId, op);
  backing.fail(false);
  assert.equal(await controller.recover(), true);
  assert.equal(controller.snapshot().pending, null);
  assert.equal(controller.snapshot().receipt?.accepted_transfer, task);
  assert.deepEqual(calls, ["mutate", op, op]);
  assert.equal(acceptQueries, 1);
});

test("Move acceptance rejects mismatched source, operation, owner, unsafe progress and unaccepted sequence", () => {
  const task = acceptedMove();
  assert.equal(checkedFileSubmission({ ...effect("prepared"), accepted_transfer: task }, op, "source-workspace").state, "prepared");
  const wrong: TransferTaskStatus[] = [
    { ...task, identity: { ...task.identity, source_id: "other-source" } },
    { ...task, identity: { ...task.identity, idempotency_key: nextOp } },
    { ...task, owner: { member_id: "owner", display_name: null } },
    { ...task, direction: "download" }, { ...task, can_cancel: true }, { ...task, accepted_sequence: 0 },
    { ...task, revision: 0 }, { ...task, verified_bytes: 6 }, { ...task, sent_bytes: Number.NaN },
    { ...task, sent_bytes: 6 },
    { ...task, identity: { ...task.identity, transfer_id: "" } },
    { ...task, identity: { ...task.identity, transfer_id: "a".repeat(129) } },
    { ...task, identity: { ...task.identity, transfer_id: "with space" } },
  ];
  for (const invalid of wrong) assert.throws(() => checkedFileSubmission({ ...effect("prepared"), accepted_transfer: invalid }, op,
    "source-workspace"), { code: "local_files.response_binding_invalid" });
  // Deliberately malformed native IPC data still has no renderer source hint.
  for (const identity of [{ ...task.identity, source_id: 42 }, { ...task.identity, transfer_id: {} }]) {
    const malformed = { ...effect("prepared"), accepted_transfer: { ...task, identity } } as unknown as Parameters<typeof checkedFileSubmission>[0];
    assert.throws(() => checkedFileSubmission(malformed, op), { code: "local_files.response_binding_invalid" });
  }
});

test("a real accepted Unknown Move stays Unknown and permits later independent display actions without replay", async () => {
  let sends=0;const task={...acceptedMove(),state:"effect_uncertain" as const};
  const runtime:LocalFilesActionsPort={source:"native_owner",mutate:async request=>{
    sends++;if(sends===1)throw new Error("lost ACK");return effect("applied",request.operation_id);
  },lookup:async id=>effect("reconcile_required",id),lookupAccepted:async()=>task};
  const ids=[op,nextOp];const controller=new LocalFilesActionsController(runtime,()=>ids.shift()!);
  assert.equal(await controller.submit(browse(),{kind:"rename",entryRef:file,name:"other.bin"}),false);
  assert.equal(await controller.recover(),true);
  assert.equal(controller.snapshot().receipt?.state,"reconcile_required");
  assert.equal(controller.snapshot().receipt?.accepted_transfer?.state,"effect_uncertain");
  assert.equal(controller.snapshot().pending,null);
  assert.equal(await controller.submit(browse(),{kind:"mkdir",name:"independent"}),true);
  assert.equal(sends,2);
});
