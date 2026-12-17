import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { transform } from "esbuild";

const source = await readFile(
  new URL("../../tool_packages/modules/system.resource_manager/frontend/content-worksheet.ts", import.meta.url),
  "utf8",
);
const { code } = await transform(source, { loader: "ts", format: "esm" });
const { prepareFields } = await import(
  `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`
);

const facts = {
  field_table_revision: "fixture-v1",
  rows: [
    { row_ref: "r1", local: [], media: { audio: { channels: 2 } } },
    { row_ref: "r2", local: [], media: null },
  ],
  common: [],
  templates: {
    audio: ["Audio", "Audio", [["mood", "Mood", "tags", "Mood"]], ["genre"]],
    lessons: [
      "Lesson",
      "Lesson",
      [["topic", "Topic", "subjects", "Topic", { required: true }]],
      [],
    ],
  },
  terms: [["audio", "mood", "calm"], ["lessons", "topic", "math"]],
  formats: { tags: "list", subjects: "subjects" },
  subject_choices: { math: "Math" },
  source_hints: {
    common: [],
    sites: { genre: ["Genre site"] },
    reading: { audio: "Look for production or composition reviews" },
  },
};

test("Resource worksheet reads one frozen input and returns only selected branch and per-item specs", async () => {
  const observed = [];
  const result = await prepareFields({
    arguments: { rows: [{ row_ref: "r1", template: "audio" }] },
    describeInput: (key) => {
      observed.push(key);
      return facts;
    },
  });
  assert.deepEqual(observed, ["resource.content.worksheet"]);
  assert.equal(result.status, "succeeded");
  assert.deepEqual(Object.keys(result.result.branches), ["audio"]);
  assert.deepEqual(result.result.branches.audio.retrieval_fields, ["mood"]);
  assert.deepEqual(result.result.rows, [
    {
      row_ref: "r1",
      template: "audio",
      local: [],
      local_evidence: { media: { audio: { channels: 2 } } },
    },
  ]);
  assert.ok(result.result.source_hints.sites.genre);
  assert.equal(result.result.subject_choices, undefined);
});

test("Resource worksheet rejects invented or repeated row ids and never adds hints offline", async () => {
  for (const rows of [
    [{ row_ref: "r3", template: "audio" }],
    [
      { row_ref: "r1", template: "audio" },
      { row_ref: "r1", template: "lessons" },
    ],
    [{ row_ref: "r1", template: "unknown" }],
  ]) {
    const result = await prepareFields({
      arguments: { rows },
      describeInput: () => facts,
    });
    assert.equal(result.error.code, "resource.content_index.worksheet_invalid_selection");
  }
  const result = await prepareFields({
    arguments: { rows: [{ row_ref: "r2", template: "lessons" }] },
    describeInput: () => ({ ...facts, source_hints: null }),
  });
  assert.equal(result.status, "succeeded");
  assert.equal(result.result.source_hints, undefined);
  assert.equal(result.result.branches.lessons.reading_search, undefined);
  assert.deepEqual(result.result.rows[0].local_evidence, {});
});
