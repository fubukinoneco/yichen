import assert from "node:assert/strict";
import test from "node:test";
import type { LocalFileEntryView } from "../../../.tmp/yichen-contracts/index.js";
import { localFileDisplay, localFilesDisplayEntries } from "../src/modules/local-files/local-files-display.js";
import { fileCommands } from "../src/modules/local-files/local-files-presentation.js";

const entry = (name: string, bytes: number | null, kind: "file" | "directory" = "file"): LocalFileEntryView => ({
  entry_ref: name, display_name: name, kind, byte_length: bytes, revision: "fixture", allowed_actions: [], mutation_actions: [],
});

test("file display sorts only supplied rows, keeps folders first and does not mutate the browse projection", () => {
  const rows = [entry("file10.txt", 10), entry("folder10", null, "directory"), entry("file2.txt", 2), entry("folder2", null, "directory"), entry("unknown", null)];
  const original = [...rows];
  assert.deepEqual(localFilesDisplayEntries(rows, "", "name", false).map(row => row.display_name), ["folder2", "folder10", "file2.txt", "file10.txt", "unknown"]);
  assert.deepEqual(localFilesDisplayEntries(rows, "", "name", true).slice(0, 2).map(row => row.kind), ["directory", "directory"]);
  assert.deepEqual(localFilesDisplayEntries(rows, "file", "size", true).map(row => row.byte_length), [10, 2]);
  assert.deepEqual(localFilesDisplayEntries(rows, "不存在", "name", false), []);
  assert.deepEqual(rows, original);
});

test("file type symbols use display metadata without granting an open or mutation action", () => {
  for (const [name, kind] of [["report.docx", "document"], ["data.xlsx", "workbook"], ["deck.pptx", "presentation"], ["cover.png", "image"], ["voice.mp3", "audio"], ["clip.mp4", "video"], ["archive.zip", "archive"]] as const) {
    const value = entry(name, 64);
    assert.equal(localFileDisplay(value).kind, kind);
    assert.deepEqual(fileCommands(null, value, "native_owner", true), []);
    assert.equal(localFilesDisplayEntries([value], "", "type", false)[0], value);
  }
  assert.equal(localFileDisplay(entry("unrecognized.binary", null)).kind, "file");
  assert.equal(localFilesDisplayEntries([entry("cover.PNG", 0)], "图片", "name", false).length, 1);
});
