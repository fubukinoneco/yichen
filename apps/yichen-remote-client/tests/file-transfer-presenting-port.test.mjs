import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({ entryPoints: [fileURLToPath(new URL("../frontend/src/file-transfer-port.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
const { createFileTransferPort } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const A = { scope_epoch: "synthetic-epoch", workspace_id: "3".repeat(32), source_revision: "1".repeat(32) };
const identity = () => ({ protocol_version: 1, source_id: A.workspace_id, transfer_id: "7".repeat(32), idempotency_key: "8".repeat(64) });
const view = () => ({ workspace_id: A.workspace_id, receipt: null, task: { identity: identity(), category: "file", direction: "download",
  state: "paused", total_bytes: 20, verified_bytes: 10, sent_bytes: 10, accepted_sequence: 1, revision: 2,
  display_name: null, owner: null, can_cancel: true, error: null } });
const broker = (overrides = {}) => ({
  localFilesRead() { assert.fail("unexpected metadata request"); },
  transferQueue() { assert.fail("unexpected queue request"); },
  transferQuery() { assert.fail("unexpected query request"); },
  transferCancelDownload() { assert.fail("unexpected cancel request"); },
  ...overrides,
});
const code = (expected) => (actual) => actual === expected;

const bytesBuilt = await build({ stdin: { contents: `
  export * from "./file-bytes-port.ts";
  export { SessionMutationIntents, selectionKey } from "./session-mutations.ts";
  export { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.ts";
`, loader: "ts", resolveDir: fileURLToPath(new URL("../frontend/src/", import.meta.url)) },
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
const { createFileBytesPort, originalFileUpload, originalFileDownload, SessionMutationIntents, selectionKey, RemoteMutationKeyLease } =
  await import(`data:text/javascript;base64,${Buffer.from(bytesBuilt.outputFiles[0].text).toString("base64")}`);
const completedView = (direction = "download") => ({ ...view(), receipt: { size_bytes: 20, sha256: "a".repeat(64) },
  task: { ...view().task, state: "completed", direction, total_bytes: 20, verified_bytes: 20 } });
const uploadDraft = () => ({ workspace_id: A.workspace_id, picker_item_ref: "f".repeat(64), parent_ref: "a".repeat(64), name: "source.bin" });
const downloadDraft = () => ({ workspace_id: A.workspace_id, entry_ref: "a".repeat(64), expected_revision: "b".repeat(64),
  expected_total_bytes: 20, destination_item_ref: "d".repeat(64), name: "system-chosen-destination.bin" });

test("trusted bytes adapter consumes original finite native commands and rejects wrong-source or unreceipted completion", async () => {
  const calls = [], selected = { ...A };
  const bytes = createFileBytesPort(selected, {
    async transferUpload(selection, request) { calls.push({ selection, request }); return completedView("upload"); },
    async transferDownload(selection, request) { calls.push({ selection, request }); return completedView(); },
  });
  selected.workspace_id = "9".repeat(32);
  const upload = { ...uploadDraft(), operation_id: "original-upload" }, download = { ...downloadDraft(), operation_id: "original-download" };
  await bytes.upload(upload); await bytes.download(download);
  assert.deepEqual(calls, [{ selection: A, request: upload }, { selection: A, request: download }]);
  await assert.rejects(bytes.download({ ...download, workspace_id: "9".repeat(32) }), code("remote.request_context_changed"));
  assert.equal(calls.length, 2);
  for (const invalid of [{ ...completedView(), receipt: null }, { ...completedView(), workspace_id: "wrong-source" },
    { ...completedView(), receipt: { size_bytes: 20, sha256: "invalid-receipt-digest" } },
    { ...completedView(), receipt: { size_bytes: 19, sha256: "a".repeat(64) } }, completedView("upload")]) {
    const forged = createFileBytesPort(A, { async transferDownload() { return invalid; }, async transferUpload() { assert.fail(); } });
    await assert.rejects(forged.download(download), code("remote.mutation_effect_uncertain"));
  }
  for (const input of Object.keys(bytesBuilt.metafile.inputs)) assert.doesNotMatch(input, /(?:native\.ts|@tauri|ipc-client)/);
});

test("file intents survive view removal and explicit retry retains the exact native choice, target and original operation", async () => {
  const calls = []; let attempt = 0;
  const bytes = createFileBytesPort(A, {
    async transferUpload(selection, request) {
      calls.push(structuredClone({ selection, request }));
      if (++attempt === 1) throw "transfer.effect_uncertain";
      return completedView("upload");
    }, async transferDownload() { assert.fail(); },
  });
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => "original-operation"));
  owner.select([A]); const scope = selectionKey(A), draft = uploadDraft();
  const execute = originalFileUpload(bytes, draft); draft.parent_ref = "9".repeat(64); draft.name = "changed.bin";
  const id = owner.submit(scope, "files", "original upload", execute);
  await new Promise(setImmediate);
  assert.equal(owner.snapshot(scope).items[0].status, "unknown");
  // Unmounting a subscriber does not own the native request or delete its intent.
  const unsubscribe = owner.subscribe(scope, () => {}); unsubscribe();
  owner.retry(scope, id); await new Promise(setImmediate);
  assert.deepEqual(calls[0], calls[1]);
  assert.equal(calls[0].request.operation_id, "original-operation"); assert.equal(calls[0].request.name, "source.bin");
  assert.equal(owner.snapshot(scope).items.length, 0); assert.equal(owner.snapshot(scope).commitRevision, 1);
});

test("download uses the genuine destination choice name and source revision invalidation never moves the original intent", async () => {
  const calls = [];
  const bytes = createFileBytesPort(A, { async transferUpload() { assert.fail(); }, async transferDownload(selection, request) {
    calls.push(structuredClone({ selection, request })); throw "transfer.effect_uncertain";
  } });
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => "same-download-operation"));
  owner.select([A]); const scope = selectionKey(A), draft = downloadDraft();
  const id = owner.submit(scope, "files", "original download", originalFileDownload(bytes, draft));
  await new Promise(setImmediate); owner.retry(scope, id); await new Promise(setImmediate);
  assert.deepEqual(calls[0], calls[1]); assert.equal(calls[0].request.name, "system-chosen-destination.bin");
  assert.equal(calls[0].request.destination_item_ref, draft.destination_item_ref);
  owner.select([{ ...A, source_revision: "2".repeat(32) }]);
  assert.equal(owner.snapshot(scope).items.length, 0);
  assert.throws(() => owner.retry(scope, id), code("remote.request_context_changed"));
  assert.equal(calls.length, 2, "a changed source revision does not re-enqueue or bind the old choice to the new context");
});

test("the injected file port preserves four readonly requests and original source without loading native defaults", async () => {
  const calls = [], selected = { ...A };
  const published = { entries: [], next_after: "a:next" };
  const targets = { targets: [], next_after: null };
  const entry = { entry_ref: "a".repeat(64), display_name: "Synthetic", kind: "directory", revision: "b".repeat(64), byte_length: null, allowed_actions: ["list"] };
  const listed = { directory_ref: entry.entry_ref, revision: entry.revision, entries: [entry], next_cursor: "c".repeat(64) };
  const port = createFileTransferPort(selected, broker({ async localFilesRead(selection, read) {
    calls.push(structuredClone({ selection, read }));
    return read.kind === "enter_published_entry" ? { kind: read.kind, entry }
      : { kind: read.kind, page: { published_entries: published, directory_targets: targets, list: listed }[read.kind] };
  } }));
  selected.workspace_id = "9".repeat(32);
  assert.deepEqual(await port.publishedEntries({ after: "a:original", page_size: 2 }), published);
  assert.deepEqual(await port.directoryTargets({ after: null, page_size: 2 }), targets);
  assert.deepEqual(await port.enterPublishedEntry({ kind: "root", root_id: "synthetic-root", security_generation: 1 }), entry);
  assert.deepEqual(await port.list({ directory_ref: entry.entry_ref, cursor: "d".repeat(64), page_size: 2 }), listed);
  assert.deepEqual(calls, [
    { selection: A, read: { kind: "published_entries", request: { after: "a:original", page_size: 2 } } },
    { selection: A, read: { kind: "directory_targets", request: { after: null, page_size: 2 } } },
    { selection: A, read: { kind: "enter_published_entry", request: { selector: { kind: "root", root_id: "synthetic-root", security_generation: 1 } } } },
    { selection: A, read: { kind: "list", request: { directory_ref: entry.entry_ref, cursor: "d".repeat(64), page_size: 2 } } },
  ]);
  assert.equal(port.nativeBytesAvailable, false);
  assert.equal(port.upload, undefined);
  assert.equal(port.download, undefined);
  for (const input of Object.keys(built.metafile.inputs)) {
    assert.doesNotMatch(input, /(?:native\.ts|@tauri|yichen-desktop\/src-tauri|ipc-client)/);
  }
  port.dispose();
});

test("queue and query preserve exact task identity and only a current downloadable task can be cancelled", async () => {
  const calls = [];
  const port = createFileTransferPort(A, broker({
    async transferQueue(selection, request) { calls.push({ selection, request }); return { workspace_id: A.workspace_id, tasks: [view().task], next_sequence: 1 }; },
    async transferQuery(selection, request) { calls.push({ selection, request }); return view(); },
    async transferCancelDownload(selection, request) { calls.push({ selection, request }); return view(); },
  }));
  await port.queue(0, 1);
  await port.query(identity());
  await port.cancelDownload(view());
  assert.deepEqual(calls, [
    { selection: A, request: { workspace_id: A.workspace_id, after_sequence: 0, limit: 1 } },
    { selection: A, request: { workspace_id: A.workspace_id, identity: identity() } },
    { selection: A, request: { workspace_id: A.workspace_id, identity: identity(), expected_revision: 2 } },
  ]);
  for (const change of [
    (value) => { value.workspace_id = "9".repeat(32); },
    (value) => { value.task.identity.source_id = "9".repeat(32); },
    (value) => { value.task.direction = "upload"; },
    (value) => { value.task.can_cancel = false; },
  ]) {
    const invalid = view(); change(invalid);
    await assert.rejects(port.cancelDownload(invalid));
  }
  assert.equal(calls.length, 3, "renderer preconditions never create a new task or send rejected cancellations");
  const wrong = view(); wrong.task.identity.transfer_id = "9".repeat(32);
  const other = createFileTransferPort(A, broker({ async transferQuery() { return wrong; } }));
  await assert.rejects(other.query(identity()), code("remote.response_binding_invalid"));
  port.dispose(); other.dispose();
});

test("retired file views discard readonly replies but cannot turn an accepted cancel into a no-effect failure", async () => {
  let finish, calls = 0;
  const read = createFileTransferPort(A, broker({ transferQuery() { calls += 1; return new Promise((resolve) => { finish = resolve; }); } }));
  const old = read.query(identity());
  read.dispose(); finish(view());
  await assert.rejects(old, code("remote.request_context_changed"));
  await assert.rejects(read.query(identity()), code("remote.request_context_changed"));
  assert.equal(calls, 1);
  const mutation = createFileTransferPort(A, broker({ transferCancelDownload() { calls += 1; return new Promise((resolve) => { finish = resolve; }); } }));
  const accepted = mutation.cancelDownload(view());
  mutation.dispose(); finish(view());
  await assert.rejects(accepted, code("remote.mutation_effect_uncertain"));
  assert.equal(calls, 2, "view disposal releases display ownership, not an accepted Host task");
});

test("unknown cancel remains one original task call and wrong metadata action is rejected", async () => {
  const calls = [];
  const port = createFileTransferPort(A, broker({ async transferCancelDownload(selection, request) {
    calls.push({ selection, request }); throw "remote.mutation_effect_uncertain";
  }, async localFilesRead() { return { kind: "directory_targets", page: { targets: [], next_after: null } }; } }));
  await assert.rejects(port.cancelDownload(view()), code("remote.mutation_effect_uncertain"));
  assert.deepEqual(calls, [{ selection: A, request: { workspace_id: A.workspace_id, identity: identity(), expected_revision: 2 } }]);
  await assert.rejects(port.publishedEntries({ after: null, page_size: 2 }), code("remote.resource_response_binding_invalid"));
  port.dispose();
});
