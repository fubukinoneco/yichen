import assert from "node:assert/strict";
import { test } from "node:test";
import { readNativeLocalFilePreview } from "../src/platform/local-file-preview-runtime.js";
import type { LocalFileEntryView } from "../../../.tmp/yichen-contracts/index.js";

const entry: LocalFileEntryView = { entry_ref: "a".repeat(64), display_name: "note.txt", kind: "file",
  revision: "r1", byte_length: 100_000, allowed_actions: ["read_preview"] };
const selection = { view: { view_ref: "b".repeat(64), page_generation: 2 }, entry };

test("file previews use the existing owner lease and bounded read, not attachment registration", async () => {
  const calls: unknown[] = [];
  const result = await readNativeLocalFilePreview(selection, async (operation, args) => {
    calls.push([operation, args]); return [65, 66];
  });
  assert.deepEqual([...result.bytes], [65, 66]);
  assert.equal(result.truncated, true);
  assert.deepEqual(calls, [["local_files_read_preview", { view: selection.view,
    entryRef: entry.entry_ref, expectedRevision: "r1", maxBytes: 65_536 }]]);
  await assert.rejects(readNativeLocalFilePreview({ ...selection, entry: { ...entry, allowed_actions: ["download"] } },
    async () => assert.fail("download is not preview authority")), /local_files.denied/);
});

test("file previews reject oversized or non-byte native replies", async () => {
  await assert.rejects(readNativeLocalFilePreview(selection, async () => new ArrayBuffer(65_537)), /preview_invalid/);
  for (const invalid of [[256], [-1], [0.5], [NaN]]) {
    await assert.rejects(readNativeLocalFilePreview(selection, async () => invalid), /preview_invalid/);
  }
  const empty = await readNativeLocalFilePreview({ ...selection, entry: { ...entry, byte_length: 0 } }, async () => new ArrayBuffer(0));
  assert.equal(empty.truncated, false);
});
