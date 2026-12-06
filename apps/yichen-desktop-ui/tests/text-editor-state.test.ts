import assert from "node:assert/strict";
import test from "node:test";

import type {
  TextEditorConfiguration,
  TextEditorContent,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  createTextEditorSubmission,
  serializedContentBytes,
  serializeTextEditorRichDocument,
  validateTextEditorConfiguration,
  wrapTextSelection,
} from "../src/tools/text-editor/text-editor-state.js";

function configuration(
  format: TextEditorConfiguration["format"],
): TextEditorConfiguration {
  return {
    contract_version: 2,
    editor_id: "editor-01",
    format,
    read_only: false,
    enabled_features:
      format === "markdown"
        ? ["selection", "undo_redo", "markdown_formatting"]
        : ["selection", "undo_redo"],
    max_content_bytes: 65_536,
  };
}

test("plain Markdown and rich text share one revision-bound submission", () => {
  for (const content of [
    { format: "plain_text", text: "plain", rich_document: null },
    { format: "markdown", text: "**markdown**", rich_document: null },
    {
      format: "rich_text",
      text: "rich",
      rich_document: { root: { type: "root", children: [] } },
    },
  ] satisfies TextEditorContent[]) {
    const submission = createTextEditorSubmission(
      configuration(content.format),
      content,
      {
        target_type: "journal.entry",
        target_id: "entry-01",
        expected_revision: 4,
      },
    );
    assert.equal(submission.content.format, content.format);
    assert.equal(submission.write_precondition.expected_revision, 4);
    assert.equal(submission.editor_id, "editor-01");
  }
});

test("configuration rejects cross-format features and read-only submission", () => {
  const invalid = configuration("plain_text");
  invalid.enabled_features = ["markdown_formatting"];
  assert.throws(() => validateTextEditorConfiguration(invalid));

  const readOnly = configuration("plain_text");
  readOnly.read_only = true;
  assert.throws(() =>
    createTextEditorSubmission(
      readOnly,
      { format: "plain_text", text: "value", rich_document: null },
      {
        target_type: "journal.entry",
        target_id: "entry-01",
        expected_revision: 1,
      },
    ),
  );
});

test("Markdown formatting wraps only the current selection", () => {
  assert.deepEqual(wrapTextSelection("alpha beta", 6, 10, "**"), {
    text: "alpha **beta**",
    selectionStart: 8,
    selectionEnd: 12,
  });
});

test("content byte accounting stays identical to the wire JSON", () => {
  const contents = [
    {
      format: "plain_text",
      text: 'plain "quoted" \\ text\nwith a null escape \0',
      rich_document: null,
    },
    {
      format: "markdown",
      text: "中文、emoji \u{1f642} and an unpaired surrogate \ud800",
      rich_document: null,
    },
    {
      format: "rich_text",
      text: "rich 中文 \u{1f642}",
      rich_document: {
        root: {
          children: [
            {
              children: [
                { text: "rich 中文 \u{1f642}", type: "text", version: 1 },
              ],
              type: "paragraph",
              version: 1,
            },
          ],
          type: "root",
          version: 1,
        },
      },
    },
  ] satisfies TextEditorContent[];
  const encoder = new TextEncoder();

  for (const content of contents) {
    assert.equal(
      serializedContentBytes(content),
      encoder.encode(JSON.stringify(content)).byteLength,
    );
  }
});

test("rich document serialization is handed from validation to editor open", () => {
  let rootReads = 0;
  const richDocument = Object.defineProperty({}, "root", {
    enumerable: true,
    get() {
      rootReads += 1;
      return { children: [], type: "root", version: 1 };
    },
  }) as Record<string, unknown>;

  const content: TextEditorContent = {
    format: "rich_text",
    text: "",
    rich_document: richDocument,
  };
  serializedContentBytes(content);
  const serialized = serializeTextEditorRichDocument(richDocument);

  assert.match(serialized, /"type":"root"/);
  assert.equal(rootReads, 1);
});
