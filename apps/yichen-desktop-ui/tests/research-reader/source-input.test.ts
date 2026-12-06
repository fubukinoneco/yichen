import assert from "node:assert/strict";
import test from "node:test";
import { createHash } from "node:crypto";
import type { ComponentWorkbenchAssetBinding } from "../../src/components/component-standard-tools/llm-workbench.js";
import { requireStandardDocumentReaderTool } from "../../src/tools/standard-tools/document-reader.js";
import { prepareReadingTaskSource, validateReadingSourceBinding } from "../../../../components/system/yichen.research_reader/frontend/source-input.js";
import manifest from "../../../../components/system/yichen.research_reader/component.json" with { type: "json" };

function sourceFixture(text = "Synthetic source.\n\nA second paragraph.") {
  let bytes = new TextEncoder().encode(text);
  let pickerLive = false, handleIndex = 0;
  let beforeFreeze: (() => void) | null = null;
  let afterFreeze: (() => void) | null = null;
  let afterSelect: (() => void) | null = null;
  const calls: string[] = [];
  // Test-only native owner model: frozen inputs are independent of picker refs.
  const frozen = new Map<string, Uint8Array>();
  const picker: Parameters<typeof prepareReadingTaskSource>[0] = {
    select: async request => {
      calls.push("select"); pickerLive = true; afterSelect?.();
      return { request_id: request.request_id, status: "selected", selection_id: "synthetic-selection", expires_at_unix_ms: Date.now() + 60_000,
        items: [{ item_ref: "synthetic-picker-ref", display_name: "synthetic.txt", kind: "file", size_bytes: bytes.byteLength }] };
    },
    readFile: async ref => { assert.equal(pickerLive, true); assert.equal(ref, "synthetic-picker-ref"); calls.push("read"); return bytes.slice(); },
    prepareAssetReference: async (assetId, ref) => {
      assert.equal(pickerLive, true); assert.equal(ref, "synthetic-picker-ref"); calls.push("prepare"); beforeFreeze?.();
      const handleId = `wai-v1-synthetic-${++handleIndex}`;
      const snapshot = bytes.slice(); frozen.set(handleId, snapshot); afterFreeze?.();
      return { asset_id: assetId, handle: { handle_id: handleId, kind: "file", mime_type: "text/plain", display_name: "synthetic.txt",
        size_bytes: snapshot.byteLength, sha256: createHash("sha256").update(snapshot).digest("hex"), expires_at_unix_ms: Date.now() + 3_600_000 } };
    },
    releaseReferences: async refs => { calls.push("release"); pickerLive = false; return { released_item_refs: [...refs] }; },
  };
  const control = new AbortController();
  return { picker, calls, frozen, control,
    beforeFreeze: (hook: () => void) => { beforeFreeze = hook; },
    afterFreeze: (hook: () => void) => { afterFreeze = hook; },
    afterSelect: (hook: () => void) => { afterSelect = hook; },
    setText: (value: string) => { bytes = new TextEncoder().encode(value); },
    prepare: () => prepareReadingTaskSource(picker, requireStandardDocumentReaderTool(), { signal: control.signal, progress: () => {} }, () => "synthetic-request"),
  };
}

test("the source is parsed and independently frozen before the original picker reference is released", async () => {
  const f = sourceFixture(); const result = await f.prepare(); assert.ok(result);
  assert.deepEqual(f.calls, ["select", "read", "prepare", "release"]);
  assert.equal(result.binding.asset_id, result.source.source.id);
  assert.equal(result.binding.handle.sha256, result.source.fingerprint);
  const frozen = f.frozen.get(result.binding.handle.handle_id); assert.ok(frozen);
  assert.equal(createHash("sha256").update(frozen).digest("hex"), result.source.fingerprint);
  f.setText("The original file changed after selection.");
  assert.equal(createHash("sha256").update(frozen).digest("hex"), result.source.fingerprint);
});

test("repeated explicit prepares get independent native input leases and never repurpose an old handle", async () => {
  const f = sourceFixture(); const first = await f.prepare(); const second = await f.prepare();
  assert.ok(first); assert.ok(second);
  assert.equal(first.source.fingerprint, second.source.fingerprint);
  assert.notEqual(first.binding.handle.handle_id, second.binding.handle.handle_id);
  assert.equal(f.frozen.size, 2);
  assert.equal(f.calls.filter(call => call === "release").length, 2);
});

test("cancellation before selection and after picker return does not prepare a Task input", async () => {
  const early = sourceFixture(); early.control.abort(); await assert.rejects(early.prepare(), /source.cancelled/); assert.deepEqual(early.calls, []);
  const selected = sourceFixture(); selected.afterSelect(() => selected.control.abort());
  await assert.rejects(selected.prepare(), /source.cancelled/);
  assert.deepEqual(selected.calls, ["select", "release"]); assert.equal(selected.frozen.size, 0);
});

test("cancellation or an unknown response during native freeze never accepts or retries that binding", async () => {
  const cancelled = sourceFixture(); cancelled.afterFreeze(() => cancelled.control.abort());
  await assert.rejects(cancelled.prepare(), /source.cancelled/);
  assert.equal(cancelled.frozen.size, 1); assert.deepEqual(cancelled.calls, ["select", "read", "prepare", "release"]);
  const unknown = sourceFixture(); unknown.afterFreeze(() => { throw new Error("synthetic.transport_unknown"); });
  await assert.rejects(unknown.prepare(), /transport_unknown/);
  assert.equal(unknown.frozen.size, 1); assert.equal(unknown.calls.filter(call => call === "prepare").length, 1);
  assert.equal(unknown.calls.at(-1), "release");
});

test("a source changed between preview and native freeze is rejected with the picker lease released", async () => {
  const f = sourceFixture(); f.beforeFreeze(() => f.setText("A different source."));
  await assert.rejects(f.prepare(), /input_binding_mismatch/);
  assert.deepEqual(f.calls, ["select", "read", "prepare", "release"]);
});

test("source bindings with stale leases or wrong source identities, lengths and digests are not accepted", async () => {
  const f = sourceFixture(); const result = await f.prepare(); assert.ok(result);
  const variants: ComponentWorkbenchAssetBinding[] = [
    { ...result.binding, asset_id: "another-source" },
    { ...result.binding, handle: { ...result.binding.handle, sha256: "0".repeat(64) } },
    { ...result.binding, handle: { ...result.binding.handle, size_bytes: result.source.sourceBytes + 1 } },
    { ...result.binding, handle: { ...result.binding.handle, expires_at_unix_ms: 1 } },
  ];
  for (const binding of variants) assert.throws(() => validateReadingSourceBinding(result.source, binding), /input_binding_mismatch/);
});

test("the formal author declares one existing component Task producer and the source preparation feature", () => {
  assert.deepEqual(manifest.task_types, [{ type_id: "yichen.research_reader.research", type_version: 1, owner_adapter: "workbench.component.v2", display_name: "研读任务", actions: ["cancel"] }]);
  const picker = manifest.content.tool_requirements.find(requirement => requirement.package_id === "yichen.system_file_picker"); assert.ok(picker);
  assert.ok(picker.feature_slices.includes("file_picker.prepare_asset_reference"));
  const surface = manifest.content.surfaces[0]!;
  assert.ok(surface.tool_feature_slices.includes("file_picker.prepare_asset_reference"));
  assert.deepEqual(surface.tool_feature_slices, [...new Set(surface.tool_feature_slices)].sort());
});
