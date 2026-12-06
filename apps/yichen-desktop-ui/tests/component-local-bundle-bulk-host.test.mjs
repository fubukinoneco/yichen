import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";

after(() => stop());
const root = fileURLToPath(new URL("../src/", import.meta.url));
const built = await build({ stdin: { contents: "export * from './components/component-local-bundle-bulk-host.ts'; export * from '../../yichen-remote-client/frontend/src/component-userdata-bulk-port.ts';",
  resolveDir: root, loader: "ts" }, bundle: true, write: false, platform: "node", format: "esm", target: "es2022" });
const { createLocalComponentBundleBulkHost, createComponentUserDataBulkPort } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
function fixture() {
  let bytes = new Uint8Array(0), writes = 0, current = true;
  let save = async body => { writes++; bytes = Uint8Array.from(body); };
  const host = createLocalComponentBundleBulkHost({ isCurrent: () => current, data: {
    read: async () => bytes, list: async () => [{ name: "file", kind: "file", size_bytes: bytes.length }],
    atomicReplace: (path, body) => save(body), delete: async () => { bytes = new Uint8Array(0); },
  } });
  const call = (method, args) => host.dispatch(method, args);
  const bridge = { beginReplace: args => call("userDataReplaceBegin", args), appendReplace: args => call("userDataReplaceChunk", args),
    sealReplace: args => call("userDataReplaceSeal", args), replaceSealed: args => call("userDataReplaceSealed", args),
    read: args => call("userDataBulkRead", args), list: args => call("userDataBulkList", args),
    readResult: args => call("userDataResultRead", args), releaseResult: args => call("userDataResultRelease", args) };
  return { host, call, bridge, client: createComponentUserDataBulkPort(bridge, () => current),
    writes: () => writes, save: next => { save = next; }, expire: () => { current = false; } };
}
test("existing entry bulk client roundtrips 240 KiB and list with the original scoped writer", async () => {
  const f = fixture(); const bytes = Uint8Array.from({ length: 240 * 1024 }, (_, index) => index % 251);
  assert.deepEqual(await f.client.userDataAtomicReplace({ relative_path: "captured/data", bytes }), { applied: true });
  assert.deepEqual((await f.client.userDataRead({ relative_path: "captured/data" })).bytes, bytes);
  assert.deepEqual(await f.client.userDataList({ relative_path: "captured" }), { entries: [{ name: "file", kind: "file", size_bytes: bytes.length }] });
  assert.equal(f.writes(), 1); await f.host.retire();
});
test("seal is not a write; original call/fingerprint binding and idempotent commit retain one sink", async () => {
  const f = fixture(); const request = { call_id: "call_one", relative_path: "captured", size_bytes: 1 };
  const start = await f.bridge.beginReplace(request);
  await f.bridge.appendReplace({ call_id: request.call_id, stage_ref: start.stage_ref, offset: 0, bytes: [8] });
  const sealed = await f.bridge.sealReplace({ call_id: request.call_id, stage_ref: start.stage_ref });
  assert.equal(f.writes(), 0);
  await assert.rejects(f.bridge.replaceSealed({ call_id: "forged", stage_ref: start.stage_ref, prepared_fingerprint: sealed.prepared_fingerprint }));
  await assert.rejects(f.bridge.replaceSealed({ call_id: request.call_id, stage_ref: start.stage_ref, prepared_fingerprint: "forged" }));
  const commit = { call_id: request.call_id, stage_ref: start.stage_ref, prepared_fingerprint: sealed.prepared_fingerprint };
  assert.deepEqual(await f.bridge.replaceSealed(commit), { applied: true });
  assert.deepEqual(await f.bridge.replaceSealed(commit), { applied: true }); assert.equal(f.writes(), 1);
  await f.host.retire();
});
test("unknown physical write is not retried as a second mutation", async () => {
  const f = fixture(); let writes = 0;
  f.save(async () => { writes++; throw Object.assign(new Error("unknown"), { code: "remote.mutation_outcome_unknown" }); });
  const start = await f.bridge.beginReplace({ call_id: "unknown", relative_path: "captured", size_bytes: 0 });
  const sealed = await f.bridge.sealReplace({ call_id: "unknown", stage_ref: start.stage_ref });
  const commit = { call_id: "unknown", stage_ref: start.stage_ref, prepared_fingerprint: sealed.prepared_fingerprint };
  await assert.rejects(f.bridge.replaceSealed(commit), { code: "remote.mutation_outcome_unknown" });
  await assert.rejects(f.bridge.replaceSealed(commit), { code: "remote.mutation_outcome_unknown" });
  assert.equal(writes, 1); await f.host.retire();
});
test("transport budgets and stale result references fail without any physical writes", async () => {
  const f = fixture();
  await assert.rejects(f.bridge.beginReplace({ call_id: "big", relative_path: "captured", size_bytes: 240 * 1024 + 1 }));
  for (let index = 0; index < 4; index++) await f.bridge.beginReplace({ call_id: `call${index}`, relative_path: "captured", size_bytes: 1 });
  await assert.rejects(f.bridge.beginReplace({ call_id: "overflow", relative_path: "captured", size_bytes: 1 }), /bulk_busy/);
  const result = await f.bridge.read({ call_id: "read", relative_path: "captured" });
  await assert.rejects(f.bridge.readResult({ call_id: "other", result_ref: result.result_ref, offset: 0, max_bytes: 32768 }));
  f.expire(); await assert.rejects(f.bridge.readResult({ call_id: "read", result_ref: result.result_ref, offset: 0, max_bytes: 32768 }));
  assert.equal(f.writes(), 0); await f.host.retire();
});

test("a repeated result release is idempotent and never restarts the physical read", async () => {
  const f = fixture(); const result = await f.bridge.read({ call_id: "read", relative_path: "captured" });
  const request = { call_id: "read", result_ref: result.result_ref };
  assert.equal(await f.bridge.releaseResult(request), null);
  assert.equal(await f.bridge.releaseResult(request), null);
  await assert.rejects(f.bridge.readResult({ ...request, offset: 0, max_bytes: 32768 }));
  await f.host.retire();
});
