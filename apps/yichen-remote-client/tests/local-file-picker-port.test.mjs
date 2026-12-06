import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({ entryPoints: [fileURLToPath(new URL("../frontend/src/local-file-picker-port.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true });
const { createLocalFilePickerPort } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const scope = { scope_epoch: "synthetic-epoch", workspace_id: "source", source_revision: "revision" };
const choice = () => ({ reference: "a".repeat(64), purpose: "upload_source", displayName: "file.bin", sizeBytes: 7 });

test("local picker sends purpose and immutable source only, never a renderer-selected path", async () => {
  const calls = [], selected = { ...scope };
  const port = createLocalFilePickerPort(selected, {
    async filePick(selection, purpose) { calls.push({ selection, purpose }); return choice(); },
    async fileDiscardUnusedChoices(selection) { calls.push({ discard: selection }); },
  });
  selected.workspace_id = "different";
  assert.deepEqual(await port.pick("upload_source"), choice());
  assert.deepEqual(calls, [{ selection: scope, purpose: "upload_source" }]);
  await assert.rejects(port.pick({ path: "C:/private/file" }), error => error === "client.selection_invalid");
  assert.equal(calls.length, 1);
  await port.dispose();
  assert.deepEqual(calls[1], { discard: scope });
  for (const input of Object.keys(built.metafile.inputs)) assert.doesNotMatch(input, /(?:native\.ts|@tauri|ipc-client)/);
});

test("a late dialog response releases only unused choices and never creates or cancels a task", async () => {
  let complete, discarded = 0;
  const port = createLocalFilePickerPort(scope, {
    filePick() { return new Promise(resolve => { complete = resolve; }); },
    async fileDiscardUnusedChoices() { discarded++; },
  });
  const pending = port.pick("upload_source");
  await assert.rejects(port.pick("upload_source"), error => error === "remote.control_busy");
  await port.dispose();
  complete(choice());
  await assert.rejects(pending, error => error === "remote.request_context_changed");
  assert.equal(discarded, 2);
  assert.equal(port.cancel, undefined);
  assert.equal(port.enqueue, undefined);
});

test("picker cancellation is not a task failure and unexpected path-bearing results are rejected", async () => {
  let answer = null, discarded = 0;
  const port = createLocalFilePickerPort(scope, {
    async filePick() { return answer; }, async fileDiscardUnusedChoices() { discarded++; },
  });
  assert.equal(await port.pick("upload_source"), null);
  for (const invalid of [{ ...choice(), path: "C:/private/file" }, { ...choice(), reference: "not-native" },
    { ...choice(), purpose: "download_destination" }, { ...choice(), sizeBytes: Number.MAX_SAFE_INTEGER }]) {
    answer = invalid;
    await assert.rejects(port.pick("upload_source"), error => error === "client.selection_invalid");
  }
  assert.equal(discarded, 4);
  await port.dispose();
});
