import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({ entryPoints: [fileURLToPath(new URL("../frontend/src/component-userdata-bulk-port.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
const { createComponentUserDataBulkPort } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const maximum = 240 * 1024;
const chunkBytes = 32 * 1024;
const stageRef = "a".repeat(64);
const prepared = "b".repeat(64);

function makeFixture({ read = Buffer.from("read bytes"), entries = [], appendUnknown = false, replaceUnknown = false } = {}) {
  let current = true;
  let sequence = 0;
  let stage;
  let effects = 0;
  const calls = [];
  const resultBodies = new Map();
  const record = (method, request) => { calls.push({ method, request }); };
  const download = (request, kind, bytes) => {
    record(kind === "file_bytes" ? "read" : "list", request);
    if (bytes === null) return null;
    const result_ref = "c".repeat(64);
    const reference = { result_ref, kind, size_bytes: bytes.length, sha256: sha(bytes), prepared_fingerprint: prepared };
    resultBodies.set(result_ref, { reference, bytes, call_id: request.call_id });
    return reference;
  };
  const bridge = {
    async beginReplace(request) {
      record("begin", request);
      if (stage) assert.equal(stage.call_id, request.call_id);
      else stage = { call_id: request.call_id, target: request.relative_path, expected: request.size_bytes,
        bytes: Buffer.alloc(0), sealed: false, applied: false };
      return { stage_ref: stageRef, next_offset: 0 };
    },
    async appendReplace(request) {
      record("append", request);
      assert.equal(request.call_id, stage.call_id);
      assert.equal(request.stage_ref, stageRef);
      assert.ok(request.bytes.length <= chunkBytes);
      const bytes = Buffer.from(request.bytes);
      if (request.offset < stage.bytes.length) assert.deepEqual(stage.bytes.subarray(request.offset, request.offset + bytes.length), bytes);
      else { assert.equal(request.offset, stage.bytes.length); stage.bytes = Buffer.concat([stage.bytes, bytes]); }
      if (appendUnknown) { appendUnknown = false; throw Object.assign(new Error("local acknowledgement lost"), { code: "remote.request_timeout" }); }
      return { next_offset: stage.bytes.length };
    },
    async sealReplace(request) {
      record("seal", request);
      assert.equal(request.call_id, stage.call_id);
      assert.equal(stage.bytes.length, stage.expected);
      stage.sealed = true;
      return { stage_ref: stageRef, size_bytes: stage.bytes.length, sha256: sha(stage.bytes), prepared_fingerprint: prepared };
    },
    async replaceSealed(request) {
      record("replace", request);
      assert.equal(request.call_id, stage.call_id);
      assert.equal(request.stage_ref, stageRef);
      assert.equal(request.prepared_fingerprint, prepared);
      assert.equal(stage.sealed, true);
      if (!stage.applied) { effects += 1; stage.applied = true; }
      if (replaceUnknown) { replaceUnknown = false; throw Object.assign(new Error("original mutation unknown"), { code: "remote.mutation_effect_uncertain" }); }
      return { applied: true };
    },
    async read(request) { return download(request, "file_bytes", read); },
    async list(request) { return download(request, "list_json", Buffer.from(JSON.stringify({ entries }))); },
    async readResult(request) {
      record("readResult", request);
      const result = resultBodies.get(request.result_ref);
      assert.equal(request.call_id, result.call_id);
      const end = Math.min(request.offset + request.max_bytes, result.bytes.length);
      return { result_ref: request.result_ref, offset: request.offset, next_offset: end,
        size_bytes: result.reference.size_bytes, sha256: result.reference.sha256,
        prepared_fingerprint: result.reference.prepared_fingerprint, bytes: [...result.bytes.subarray(request.offset, end)] };
    },
    async releaseResult(request) { record("release", request); resultBodies.delete(request.result_ref); },
  };
  const port = createComponentUserDataBulkPort(bridge, () => current, () => `userdata-call-${++sequence}`);
  return { bridge, port, calls, body: () => stage?.bytes, effects: () => effects, retire: () => { current = false; } };
}

test("the userdata bulk adapter has no ambient Desktop/native IO runtime", () => {
  assert.equal(Object.keys(built.metafile.inputs).length, 1);
  assert.equal(Object.keys(built.metafile.inputs).some(path => /@tauri|ipc-client|component-tool-native-provider/u.test(path)), false);
});

test("240 KiB all-255 replacement uses finite local turns and preserves the original facade ABI", async () => {
  const fixture = makeFixture();
  const bytes = new Uint8Array(maximum).fill(255);
  assert.deepEqual(await fixture.port.userDataAtomicReplace({ relative_path: "entry.json", bytes }), { applied: true });
  assert.deepEqual(fixture.body(), Buffer.from(bytes));
  assert.equal(fixture.effects(), 1);
  assert.equal(fixture.calls.filter(call => call.method === "begin").length, 1);
  assert.equal(fixture.calls.filter(call => call.method === "append").length, Math.ceil(maximum / chunkBytes));
  for (const call of fixture.calls) {
    assert.ok(Buffer.byteLength(JSON.stringify(call.request)) < 176 * 1024);
    assert.equal(/member_id|device_id|session_id|actor|idempotency_key|workspace_id|component_id|instance_id/u.test(JSON.stringify(call.request)), false);
  }
});

test("lost local chunk ACK repeats the identical call and range without another stage", async () => {
  const fixture = makeFixture({ appendUnknown: true });
  const request = { relative_path: "entry.json", bytes: Array(40_000).fill(255) };
  await assert.rejects(fixture.port.userDataAtomicReplace(request), /acknowledgement lost/u);
  await fixture.port.userDataAtomicReplace(request);
  assert.equal(fixture.calls.filter(call => call.method === "begin").length, 1);
  const chunks = fixture.calls.filter(call => call.method === "append");
  assert.deepEqual(chunks[0], chunks[1]);
  assert.equal(fixture.effects(), 1);
  assert.deepEqual(fixture.body(), Buffer.from(request.bytes));
});

test("unknown replacement keeps the sealed ref and original local call, never restages or changes key", async () => {
  const fixture = makeFixture({ replaceUnknown: true });
  const request = { relative_path: "entry.json", bytes: [1, 2, 3] };
  await assert.rejects(fixture.port.userDataAtomicReplace(request), /mutation unknown/u);
  await assert.rejects(fixture.port.userDataAtomicReplace({ ...request, relative_path: "other.json" }), /idempotency_conflict/u);
  await assert.rejects(fixture.port.userDataAtomicReplace({ ...request, bytes: [3, 2, 1] }), /idempotency_conflict/u);
  await fixture.port.userDataAtomicReplace(request);
  assert.equal(fixture.calls.filter(call => call.method === "begin").length, 1);
  assert.equal(fixture.calls.filter(call => call.method === "seal").length, 1);
  assert.equal(fixture.effects(), 1);
  const replace = fixture.calls.filter(call => call.method === "replace");
  assert.deepEqual(replace[0], replace[1]);
});

test("missing and empty reads remain distinct and 240 KiB raw results reassemble locally", async () => {
  for (const [read, expected] of [[null, null], [Buffer.alloc(0), new Uint8Array()], [Buffer.alloc(maximum, 255), new Uint8Array(maximum).fill(255)]]) {
    const fixture = makeFixture({ read });
    assert.deepEqual(await fixture.port.userDataRead({ relative_path: "entry.json" }), { bytes: expected });
    const chunks = fixture.calls.filter(call => call.method === "readResult");
    assert.equal(chunks.length, read === null ? 0 : Math.max(1, Math.ceil(read.length / chunkBytes)));
    assert.ok(chunks.every(call => call.request.max_bytes === chunkBytes));
  }
});

test("4096 legal Unicode and escaped names reassemble without item loss or truncation", async () => {
  const entries = Array.from({ length: 4096 }, (_, index) => ({ name: index.toString(16).padStart(4, "0")
    + (index % 2 ? "\u{1f600}" : "\u0001").repeat(124),
    kind: "file", size_bytes: maximum }));
  const fixture = makeFixture({ entries });
  const result = await fixture.port.userDataList({ relative_path: "" });
  assert.deepEqual(result.entries, entries);
  assert.equal(result.entries.length, 4096);
  assert.equal(fixture.calls.filter(call => call.method === "list").length, 1);
  const chunks = fixture.calls.filter(call => call.method === "readResult");
  assert.ok(chunks.length > 8);
  assert.ok(chunks.every(call => call.request.max_bytes === chunkBytes));
});

test("cleanup failure resumes the original complete result without capturing another read", async () => {
  const fixture = makeFixture({ read: Buffer.alloc(maximum, 255) });
  const release = fixture.bridge.releaseResult;
  let lost = true;
  fixture.bridge.releaseResult = async request => {
    if (lost) { lost = false; throw new Error("original cleanup unavailable"); }
    return release(request);
  };
  await assert.rejects(fixture.port.userDataRead({ relative_path: "entry.json" }), /cleanup unavailable/u);
  const chunkCount = fixture.calls.filter(call => call.method === "readResult").length;
  assert.deepEqual(await fixture.port.userDataRead({ relative_path: "entry.json" }), { bytes: new Uint8Array(maximum).fill(255) });
  assert.equal(fixture.calls.filter(call => call.method === "read").length, 1);
  assert.equal(fixture.calls.filter(call => call.method === "readResult").length, chunkCount);
});

test("wrong result ref or stalled cursor never becomes a partial successful userdata list", async () => {
  const fixture = makeFixture({ entries: [{ name: "entry", kind: "file", size_bytes: 0 }] });
  const original = fixture.bridge.readResult;
  fixture.bridge.readResult = async request => ({ ...await original(request), next_offset: request.offset });
  await assert.rejects(fixture.port.userDataList({ relative_path: "" }), /response_binding_invalid/u);
  fixture.bridge.readResult = original;
  assert.equal((await fixture.port.userDataList({ relative_path: "" })).entries.length, 1);
  assert.equal(fixture.calls.filter(call => call.method === "list").length, 1, "same original result call resumed");
});

test("display retirement suppresses output but does not claim to undo an accepted replacement", async () => {
  const fixture = makeFixture();
  const replace = fixture.bridge.replaceSealed;
  fixture.bridge.replaceSealed = async request => { const result = await replace(request); fixture.retire(); return result; };
  await assert.rejects(fixture.port.userDataAtomicReplace({ relative_path: "entry.json", bytes: [] }), /mutation_effect_uncertain/u);
  assert.equal(fixture.effects(), 1);
  await assert.rejects(fixture.port.userDataAtomicReplace({ relative_path: "entry.json", bytes: [] }), /tool_port_retired/u);
  assert.equal(fixture.calls.filter(call => call.method === "replace").length, 1);
});
