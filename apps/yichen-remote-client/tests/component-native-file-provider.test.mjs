import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({
  entryPoints: [fileURLToPath(new URL("../frontend/src/component-native-file-provider.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true,
});
const { createComponentNativeFileProvider } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`,
);
const captured = { componentId: "component-1", instanceId: "instance-1" };
const scope = { component_id: captured.componentId, instance_id: captured.instanceId };
const saveRequest = bytes => ({ suggested_name: "result.txt", format: "txt", mime_type: "text/plain", bytes });
const saved = size => ({ status: "saved", display_name: "result.txt", size_bytes: size,
  failure: null, message_key: "file_picker.save_saved" });
const cancelled = { status: "cancelled", display_name: null, size_bytes: null,
  failure: null, message_key: "file_picker.save_cancelled" };
function port(overrides = {}) {
  return {
    async select() { throw new Error("unused select"); },
    async enumerate() { throw new Error("unused enumerate"); },
    async read() { throw new Error("unused read"); },
    async saveBegin() { throw new Error("unused save"); },
    async saveChunk() { throw new Error("unused save"); },
    async saveFinish() { throw new Error("unused save"); },
    async release() { throw new Error("unused release"); },
    async renew() { throw new Error("unused renew"); },
    ...overrides,
  };
}

test("the original file and directory modes stay local and do not introduce a mixed wire mode", async () => {
  const calls = [];
  const provider = createComponentNativeFileProvider(captured, port({
    async select(request) {
      calls.push(request);
      return { request_id: request.request_id, status: "selected", selection_id: "selection-1",
        expires_at_unix_ms: 10_000, items: [{ item_ref: "reference-1", display_name: "input",
          kind: request.mode === "files" ? "file" : "directory" }] };
    },
  }), () => true);
  for (const mode of ["files", "directories"]) {
    const request = { request_id: "request-1", mode, multiple: false, recursive: false,
      title: null, filters: [], purpose: "component.input" };
    const result = await provider.selectComponentSystemFiles(request, scope);
    assert.equal(result.items[0].kind, mode === "files" ? "file" : "directory");
  }
  assert.equal(calls.length, 2);
  await assert.rejects(provider.selectComponentSystemFiles({ ...calls[0], mode: "files_and_directories" }, scope),
    error => error.code === "file_picker.request_invalid");
  assert.equal(calls.length, 2);
  assert.equal(provider.prepareComponentSystemFileAssetReference, undefined);
  for (const input of Object.keys(built.metafile.inputs)) assert.doesNotMatch(input, /(?:native\.ts|@tauri|ipc-client)/u);
});

test("read and byte source use only bounded ranges from the captured native reference", async () => {
  const bytes = Uint8Array.from({ length: 1_048_591 }, (_, index) => index % 251);
  const calls = [];
  const provider = createComponentNativeFileProvider(captured, port({
    async read(request) {
      calls.push(request);
      assert.equal(request.reference, "reference-1");
      assert.ok(request.max_bytes > 0 && request.max_bytes <= 1_048_576);
      const result = bytes.slice(request.offset, request.offset + Math.min(request.max_bytes, 65_536));
      return { reference_id: request.reference, offset: request.offset, bytes: [...result],
        end_of_file: request.offset + result.length === bytes.length };
    },
  }), () => true);
  assert.deepEqual(await provider.readComponentSystemFile("reference-1", scope), bytes);
  const source = provider.createComponentSystemFileByteSource("reference-1", bytes.length, scope);
  assert.equal(source.maxRangeBytes, 1_048_576);
  assert.deepEqual(await source.readRange(777, 130_001), bytes.slice(777, 130_778));
  assert.deepEqual(await source.readRange(bytes.length - 2, 10), bytes.slice(-2));
  const before = calls.length;
  assert.equal((await source.readRange(bytes.length, 10)).length, 0);
  assert.equal(calls.length, before);
  await assert.rejects(source.readRange(0, 1_048_577), error => error.code === "file_picker.byte_range_invalid");
  await assert.rejects(provider.readComponentSystemFile("reference-1", scope, { maxBytes: 33_554_433 }),
    error => error.code === "file_picker.read_invalid");
  assert.throws(() => provider.createComponentSystemFileByteSource("reference-1", 500 * 1024 * 1024, scope,
    { maxBytes: 500 * 1024 * 1024 }), error => error.code === "file_picker.byte_source_invalid");
});

test("late reads, aborted reads, scope substitution and premature EOF never disclose a result", async () => {
  let current = true, complete, reads = 0;
  const provider = createComponentNativeFileProvider(captured, port({
    read() { reads++; return new Promise(resolve => { complete = resolve; }); },
  }), () => current);
  await assert.rejects(provider.readComponentSystemFile("reference-1", { ...scope, instance_id: "other" }),
    error => error.code === "component.tool_scope_invalid");
  const signal = AbortSignal.abort();
  await assert.rejects(provider.readComponentSystemFile("reference-1", scope, { signal }),
    error => error.name === "AbortError");
  assert.equal(reads, 0);
  const pending = provider.readComponentSystemFile("reference-1", scope);
  current = false;
  complete({ reference_id: "reference-1", offset: 0, bytes: [1, 2], end_of_file: true });
  await assert.rejects(pending, error => error.code === "component.tool_port_retired");
  const changed = createComponentNativeFileProvider(captured, port({
    async read({ reference, offset }) {
      return { reference_id: reference, offset, bytes: [1], end_of_file: true };
    },
  }), () => true).createComponentSystemFileByteSource("reference-1", 3, scope);
  await assert.rejects(changed.readRange(0, 2), error => error.code === "file_picker.selected_file_changed");
});

test("already client-local save bytes never take the prepare/upload route", async () => {
  const bytes = Array.from({ length: 65_551 }, (_, index) => index % 251);
  const calls = [], written = [];
  const provider = createComponentNativeFileProvider(captured, port({
    async prepareAssetReference() { throw new Error("save must not upload to the host"); },
    async saveBegin(request) { calls.push(request); return { save_id: "save-1", result: null }; },
    async saveChunk(request) {
      assert.equal(request.save_id, "save-1");
      assert.equal(request.offset, written.length);
      assert.ok(request.bytes.length <= 32_768);
      written.push(...request.bytes);
    },
    async saveFinish(request) { assert.deepEqual(request, { save_id: "save-1" }); return saved(bytes.length); },
  }), () => true);
  assert.deepEqual(await provider.saveComponentSystemFile(saveRequest(bytes), scope), saved(bytes.length));
  assert.deepEqual(written, bytes);
  assert.deepEqual(calls, [{ suggested_name: "result.txt", format: "txt", mime_type: "text/plain", size_bytes: bytes.length }]);
  await assert.rejects(provider.saveComponentSystemFile(saveRequest([-1]), scope),
    error => error.code === "file_picker.save_invalid");
});

test("save cancellation is local, malformed saved ACKs are rejected and unknown is not success", async () => {
  const empty = createComponentNativeFileProvider(captured, port({
    async saveBegin(request) { assert.equal(request.size_bytes, 0); return { save_id: "empty-save-1", result: null }; },
    async saveFinish(request) { assert.deepEqual(request, { save_id: "empty-save-1" }); return saved(0); },
  }), () => true);
  assert.deepEqual(await empty.saveComponentSystemFile(saveRequest([]), scope), saved(0));
  const localCancel = createComponentNativeFileProvider(captured, port({
    async saveBegin() { return { save_id: null, result: cancelled }; },
  }), () => true);
  assert.deepEqual(await localCancel.saveComponentSystemFile(saveRequest([1]), scope), cancelled);
  for (const outcome of [saved(2), { ...saved(1), failure: "write_failed" }]) {
    const provider = createComponentNativeFileProvider(captured, port({
      async saveBegin() { return { save_id: "save-1", result: null }; },
      async saveChunk() {}, async saveFinish() { return outcome; },
    }), () => true);
    await assert.rejects(provider.saveComponentSystemFile(saveRequest([1]), scope),
      error => error.code === "file_picker.effect_uncertain");
  }
  let current = true;
  const retiredAfterCommit = createComponentNativeFileProvider(captured, port({
    async saveBegin() { return { save_id: "save-1", result: null }; },
    async saveChunk() {}, async saveFinish() { current = false; return saved(1); },
  }), () => current);
  await assert.rejects(retiredAfterCommit.saveComponentSystemFile(saveRequest([1]), scope),
    error => error.code === "file_picker.effect_uncertain");
  const unknown = createComponentNativeFileProvider(captured, port({
    async saveBegin() { return { save_id: "save-1", result: null }; },
    async saveChunk() {}, async saveFinish() { throw Object.assign(new Error("unknown"), { code: "file_picker.effect_uncertain" }); },
  }), () => true);
  await assert.rejects(unknown.saveComponentSystemFile(saveRequest([1]), scope),
    error => error.code === "file_picker.effect_uncertain");
});

test("only prepareAssetReference consumes the captured host bridge and returns its real handle", async () => {
  const calls = [];
  const binding = { asset_id: "input-1", handle: { handle_id: "wai-v1-original", kind: "file",
    mime_type: "text/plain", display_name: "input.txt", size_bytes: 3, sha256: "a".repeat(64), expires_at_unix_ms: 10_000 } };
  const provider = createComponentNativeFileProvider(captured, port({
    async prepareAssetReference(request) { calls.push(request); return binding; },
    async renew({ references }) { return { renewed_item_refs: [...references], expires_at_unix_ms: 10_000 }; },
    async release() { return { released_item_refs: ["not-requested"] }; },
  }), () => true);
  assert.equal(await provider.prepareComponentSystemFileAssetReference("input-1", "reference-1", scope), binding);
  assert.deepEqual(calls, [{ asset_id: "input-1", reference: "reference-1" }]);
  assert.deepEqual(await provider.renewComponentSystemFileReferences(["reference-1"], scope),
    { renewed_item_refs: ["reference-1"], expires_at_unix_ms: 10_000 });
  await assert.rejects(provider.releaseComponentSystemFileReferences(["reference-1"], scope),
    error => error.code === "file_picker.response_binding_invalid");
  await assert.rejects(provider.renewComponentSystemFileReferences(["reference-1", "reference-1"], scope),
    error => error.code === "file_picker.reference_batch_invalid");
  let current = true;
  const retiredAfterFreeze = createComponentNativeFileProvider(captured, port({
    async prepareAssetReference() { current = false; return binding; },
  }), () => current);
  await assert.rejects(retiredAfterFreeze.prepareComponentSystemFileAssetReference("input-1", "reference-1", scope),
    error => error.code === "remote.mutation_effect_uncertain");
});
