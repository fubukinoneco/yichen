import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";

after(() => stop());
const source = fileURLToPath(new URL("../src/", import.meta.url));
const built = await build({ stdin: { contents: [
  "export * from './components/component-local-bundle-standard-host.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
].join("\n"), resolveDir: source, loader: "ts" }, bundle: true, write: false, platform: "node", format: "esm",
plugins: [{ name: "unit-default-facades-not-called", setup(builder) {
  builder.onResolve({ filter: /component-standard-tools\/(system-file-picker|annotation-store|video|music|document-io)\.js$/ }, args =>
    ({ path: args.path, namespace: "unavailable-default" }));
  builder.onLoad({ filter: /.*/, namespace: "unavailable-default" }, () => ({ contents: [
    "export const requireStandardFilePickerTool = () => { throw new Error('unexpected default facade'); };",
    "export const requireStandardAnnotationStoreTool = requireStandardFilePickerTool;",
    "export const requireStandardVideoTool = requireStandardFilePickerTool;",
    "export const requireStandardMusicTool = requireStandardFilePickerTool;",
    "export const requireStandardDocumentIoTool = requireStandardFilePickerTool;",
  ].join("\n"), loader: "js" }));
} }] });
const { createLocalComponentBundleStandardHost: createHost, bindComponentStandardToolRequirements: bind } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const runtime = (requirements = []) => {
  const value = Object.freeze({ componentId: "user.standard", instanceId: "instance.standard" });
  bind(value, value.componentId, requirements); return value;
};
const fileFeatures = ["file_picker.files", "file_picker.read_bytes", "file_picker.enumerate", "file_picker.prepare_asset_reference",
  "file_picker.release", "file_picker.renew", "file_picker.save_destination"];
const req = (packageId, featureSlices) => ({ packageId, featureSlices: [...featureSlices].sort() });
const selectArgs = { request: { request_id: "select.first", mode: "files", multiple: false, recursive: false,
  title: null, filters: [], purpose: "test" } };
const file = (overrides = {}) => ({ featureSlices: fileFeatures,
  select: async () => ({ request_id: "select.first", status: "selected", selection_id: "selection.first",
    expires_at_unix_ms: Date.now() + 60000, items: [{ item_ref: "file.first", kind: "file", display_name: "test.bin", size_bytes: 40000 }] }),
  createByteSource: (_ref, size) => ({ readRange: async (_offset, length) => new Uint8Array(Math.min(size, length)).fill(7) }),
  releaseReferences: async references => ({ released_item_refs: references }),
  renewReferences: async references => ({ renewed_item_refs: references, expires_at_unix_ms: Date.now() + 60000 }),
  prepareAssetReference: async (asset, reference) => ({ asset_id: asset, item_ref: reference }),
  saveFile: async request => ({ status: "saved", display_name: request.suggested_name, size_bytes: request.bytes.length,
    failure: null, message_key: "saved" }), ...overrides });

test("finite file adapter captures true reference sizes, chunks ranges and rejects child ownership", async () => {
  const captured = runtime([req("yichen.system_file_picker", fileFeatures)]);
  const seen = [];
  const host = createHost({ runtime: captured, isCurrent: () => true, tools: { file: candidate => {
    assert.equal(candidate, captured); return file({ createByteSource: (reference, size, options) => {
      seen.push({ reference, size, options }); return { readRange: async (offset, length) => new Uint8Array(length).fill(offset ? 8 : 7) };
    } });
  } } });
  assert.deepEqual(host.supportedToolIds, ["enumerate", "prepare_asset_reference", "read", "release", "renew", "save_destination", "select"]
    .map(operation => `yichen.system_file_picker.${operation}`));
  assert.equal(host.supportsFeature("yichen.music", "music.source.local"), false);
  await assert.rejects(host.dispatch("fileRead", { reference: "foreign", offset: 0, max_bytes: 1 }), /scope_mismatch/);
  await host.dispatch("fileSelect", selectArgs);
  await assert.rejects(host.dispatch("fileRead", { reference: "file.first", offset: 0, max_bytes: 1, path: "C:/owner" }), /request_invalid/);
  const first = await host.dispatch("fileRead", { reference: "file.first", offset: 0, max_bytes: 1048576 });
  assert.equal(first.bytes.length, 32768); assert.equal(first.end_of_file, false);
  const tail = await host.dispatch("fileRead", { reference: "file.first", offset: 32768, max_bytes: 1048576 });
  assert.equal(tail.bytes.length, 7232); assert.equal(tail.end_of_file, true);
  assert.equal(seen[0].size, 40000);
  await host.dispatch("fileRelease", { references: ["file.first"] });
  await assert.rejects(host.dispatch("fileRead", { reference: "file.first", offset: 0, max_bytes: 1 }), /scope_mismatch/);
  await host.retire();
});

test("annotation adapter reuses original object owner and preserves mutation identities", async () => {
  const captured = runtime([req("yichen.annotation_store", ["annotation.records", "annotation.cas"])]);
  const object = { kind: "reader_document_sha256", sha256: "a".repeat(64) };
  const calls = [];
  const host = createHost({ runtime: captured, isCurrent: () => true, tools: { annotation: (candidate, document) => {
    assert.equal(candidate, captured); assert.deepEqual(document, object);
    return { list: async input => { calls.push(input); return { records: [], next_cursor: null }; },
      upsert: async input => { calls.push(input); return input; }, deleteRecord: async input => { calls.push(input); return input; } };
  } } });
  await host.dispatch("annotationList", { object, input: { cursor: null, limit: 10, include_deleted: false } });
  await host.dispatch("annotationDelete", { object, input: { mutation_id: "mutation.original", expected_revision: 3, record_id: "record.original" } });
  assert.deepEqual(calls[0], { cursor: null, limit: 10, includeDeleted: false });
  assert.deepEqual(calls[1], { mutationId: "mutation.original", expectedRevision: 3, recordId: "record.original" });
  await assert.rejects(host.dispatch("annotationDelete", { object: { ...object, source_person_id: "forged" }, input: {} }), /request_invalid/);
  assert.equal(calls.length, 2); await host.retire();
});

test("save transport retains one body and invokes the original sink once, including Unknown", async () => {
  const captured = runtime([req("yichen.system_file_picker", fileFeatures)]);
  let writes = 0; let rejectSave;
  const saved = [];
  const host = createHost({ runtime: captured, isCurrent: () => true, tools: { file: () => file({ saveFile: request => {
    writes += 1; saved.push(request); return new Promise((_resolve, reject) => { rejectSave = reject; });
  } }) } });
  const begin = () => host.dispatch("fileSaveBegin", { suggested_name: "test.bin", format: "bin", mime_type: "application/octet-stream", size_bytes: 3 });
  const { save_id } = await begin();
  await assert.rejects(begin(), /control_busy/);
  await host.dispatch("fileSaveChunk", { save_id, offset: 0, bytes: [1, 2] });
  await host.dispatch("fileSaveChunk", { save_id, offset: 0, bytes: [1, 2] });
  await assert.rejects(host.dispatch("fileSaveChunk", { save_id, offset: 0, bytes: [2, 2] }), /save_invalid/);
  await assert.rejects(host.dispatch("fileSaveFinish", { save_id }), /save_invalid/);
  await host.dispatch("fileSaveChunk", { save_id, offset: 2, bytes: [3] });
  const finishes = [host.dispatch("fileSaveFinish", { save_id }), host.dispatch("fileSaveFinish", { save_id })];
  const observed = finishes.map(result => assert.rejects(result, /mutation_outcome_unknown/));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(writes, 1); assert.deepEqual(saved[0].bytes, [1, 2, 3]);
  rejectSave(Object.assign(new Error("remote.mutation_outcome_unknown"), { code: "remote.mutation_outcome_unknown" }));
  await Promise.all(observed);
  await assert.rejects(host.dispatch("fileSaveFinish", { save_id }), /mutation_outcome_unknown/);
  assert.equal(writes, 1); await host.retire();
});

test("save receipt capacity is finite and never silently evicts a completed original effect", async () => {
  const host = createHost({ runtime: runtime([req("yichen.system_file_picker", fileFeatures)]), isCurrent: () => true,
    tools: { file: () => file() } });
  const begin = () => host.dispatch("fileSaveBegin", { suggested_name: "empty.bin", format: "bin", mime_type: "application/octet-stream", size_bytes: 0 });
  let first;
  for (let i = 0; i < 64; i += 1) {
    const { save_id } = await begin(); first ??= save_id;
    await host.dispatch("fileSaveFinish", { save_id });
  }
  await assert.rejects(begin(), /control_busy/);
  assert.equal((await host.dispatch("fileSaveFinish", { save_id: first })).status, "saved");
  await host.retire();
});

test("media is unavailable without the scoped protocol, then uses only captured original source receipts", async () => {
  const captured = runtime([req("yichen.video", ["video.playback", "video.source.local"])]);
  let opens = 0; const released = [];
  const tools = { video: candidate => {
    assert.equal(candidate, captured);
    return { openLocalReference: async request => {
      opens += 1; assert.equal(request.component_id, captured.componentId); assert.equal(request.instance_id, captured.instanceId);
      return { source_id: "source.original", url: "yichen-media://localhost/source.original", content_fingerprint: "b".repeat(64),
        display_name: request.display_name, mime_type: request.mime_type, size_bytes: 5, expires_at_unix_ms: Date.now() + 60000 };
    }, releaseReference: async request => { released.push(request); return { source_id: request.source_id, released: true }; } };
  } };
  const request = { component_id: captured.componentId, instance_id: captured.instanceId, reference_id: "file.original", kind: "video",
    display_name: "test.mp4", mime_type: "video/mp4" };
  const closed = createHost({ runtime: captured, isCurrent: () => true, tools });
  await assert.rejects(closed.dispatch("localMediaOpen", request), /unsupported/); assert.equal(opens, 0);
  const host = createHost({ runtime: captured, isCurrent: () => true, tools, mediaProtocolAvailable: true });
  assert.equal(host.supportsFeature("yichen.video", "video.source.local"), true);
  assert.equal(host.supportsFeature("yichen.video", "video.source.network"), false);
  await assert.rejects(host.dispatch("localMediaOpen", { ...request, instance_id: "forged" }), /scope_invalid/);
  await host.dispatch("localMediaOpen", request);
  const scope = { component_id: captured.componentId, instance_id: captured.instanceId };
  await assert.rejects(host.dispatch("localMediaRelease", { ...scope, source_id: "foreign" }), /scope_mismatch/);
  assert.equal((await host.dispatch("localMediaFingerprint", { ...scope, source_id: "source.original" })).content_fingerprint, "b".repeat(64));
  await host.dispatch("localMediaRelease", { ...scope, source_id: "source.original" });
  assert.deepEqual(released[0], { ...scope, source_id: "source.original" });
  await host.retire(); await closed.retire();
});
