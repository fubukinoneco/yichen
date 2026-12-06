import assert from "node:assert/strict";
import test from "node:test";

import {
  createTextEditorCustomStyle,
  defaultTextEditorStyleLibrary,
  deleteTextEditorStyle,
  normalizeTextEditorStyleLibrary,
  readTextEditorStyleLibrary,
  TEXT_EDITOR_CUSTOM_STYLE_LIMIT,
  TEXT_EDITOR_STYLE_METADATA_KEY,
  type TextEditorSavedStyle,
  textEditorFontFamilies,
  textEditorFontSizes,
  updateTextEditorStyle,
  writeTextEditorStyleLibrary,
} from "../src/tools/text-editor/text-editor-style-library.js";

test("default style library always contains the protected built-in styles", () => {
  const styles = defaultTextEditorStyleLibrary();

  assert.deepEqual(
    styles.map(({ id, name, builtin, blockType }) => ({
      id,
      name,
      builtin,
      blockType,
    })),
    [
      { id: "body", name: "正文", builtin: true, blockType: "paragraph" },
      { id: "heading1", name: "标题 1", builtin: true, blockType: "h1" },
      { id: "heading2", name: "标题 2", builtin: true, blockType: "h2" },
      { id: "heading3", name: "标题 3", builtin: true, blockType: "h3" },
    ],
  );
  assert.equal(textEditorFontFamilies[0]?.value, "");
  assert.equal(textEditorFontSizes[0]?.value, "");
  assert.ok(textEditorFontSizes.some((option) => option.value === "15px"));
  assert.ok(textEditorFontSizes.some((option) => option.value === "17px"));
  assert.ok(textEditorFontSizes.some((option) => option.value === "96px"));
});

test("untrusted or damaged metadata falls back safely and repairs built-ins", () => {
  for (const richDocument of [
    null,
    {},
    { [TEXT_EDITOR_STYLE_METADATA_KEY]: null },
    { [TEXT_EDITOR_STYLE_METADATA_KEY]: { schemaVersion: 2, styles: [] } },
    { [TEXT_EDITOR_STYLE_METADATA_KEY]: { schemaVersion: 1, styles: {} } },
  ]) {
    assert.deepEqual(
      readTextEditorStyleLibrary(richDocument),
      defaultTextEditorStyleLibrary(),
    );
  }

  const styles = readTextEditorStyleLibrary({
    root: { type: "root" },
    [TEXT_EDITOR_STYLE_METADATA_KEY]: {
      schemaVersion: 1,
      styles: [
        {
          id: "heading1",
          name: "  主标题  ",
          builtin: false,
          blockType: "h2",
          textFormat: 63,
          fontFamily: "url(javascript:bad)",
          fontSize: "200px",
          color: "red",
          alignment: "diagonal",
          indent: -7,
        },
        {
          id: "custom-valid",
          name: `\u0000 ${"样".repeat(45)} `,
          builtin: true,
          blockType: "quote",
          textFormat: 63,
          fontFamily: textEditorFontFamilies[1]?.value,
          fontSize: "08px",
          color: "#A1B2C3",
          alignment: "justify",
          indent: 99.8,
          ignored: "not persisted",
        },
        { id: "unsafe id", name: "discarded" },
        { id: "custom-valid", name: "duplicate" },
      ],
    },
  });

  assert.deepEqual(
    styles.slice(0, 4).map((style) => style.id),
    ["body", "heading1", "heading2", "heading3"],
  );
  assert.deepEqual(styles[1], {
    id: "heading1",
    name: "主标题",
    builtin: true,
    blockType: "h2",
    textFormat: 31,
    fontFamily: "",
    fontSize: "",
    color: "",
    alignment: "",
    indent: 0,
  });
  assert.deepEqual(styles[4], {
    id: "custom-valid",
    name: "样".repeat(40),
    builtin: false,
    blockType: "quote",
    textFormat: 31,
    fontFamily: textEditorFontFamilies[1]?.value,
    fontSize: "8px",
    color: "#a1b2c3",
    alignment: "justify",
    indent: 10,
  });
  assert.equal(styles.length, 5);
});

test("style metadata round-trips without changing the Lexical root or peers", () => {
  const root = {
    children: [{ type: "paragraph", children: [] }],
    type: "root",
  };
  const peer = { retained: true };
  const document = { root, peer };
  const created = createTextEditorCustomStyle(
    updateTextEditorStyle(defaultTextEditorStyleLibrary(), {
      ...requireStyle(defaultTextEditorStyleLibrary(), "body"),
      name: "日志正文",
      fontSize: "16px",
      color: "#334455",
    }),
    {
      name: "摘录",
      blockType: "quote",
      textFormat: 3,
      alignment: "center",
      indent: 2,
    },
  );

  const written = writeTextEditorStyleLibrary(document, created.styles);

  assert.notEqual(written, document);
  assert.equal(written.root, root);
  assert.equal(written.peer, peer);
  assert.equal(TEXT_EDITOR_STYLE_METADATA_KEY in document, false);
  assert.deepEqual(readTextEditorStyleLibrary(written), created.styles);
  assert.deepEqual(
    Object.keys(
      written[TEXT_EDITOR_STYLE_METADATA_KEY] as Record<string, unknown>,
    ).sort(),
    ["schemaVersion", "styles"],
  );
});

test("built-ins can be renamed and overwritten but cannot be deleted", () => {
  const defaults = defaultTextEditorStyleLibrary();
  const body = requireStyle(defaults, "body");
  const updated = updateTextEditorStyle(defaults, {
    ...body,
    name: "基本正文",
    builtin: false,
    blockType: "h3",
    textFormat: 5,
    fontFamily: textEditorFontFamilies[2]?.value ?? "",
    fontSize: "18px",
    color: "#ABCDEF",
    alignment: "right",
    indent: 4,
  });

  assert.deepEqual(requireStyle(updated, "body"), {
    id: "body",
    name: "基本正文",
    builtin: true,
    blockType: "h3",
    textFormat: 5,
    fontFamily: textEditorFontFamilies[2]?.value,
    fontSize: "18px",
    color: "#abcdef",
    alignment: "right",
    indent: 4,
  });
  assert.throws(
    () => deleteTextEditorStyle(updated, "body"),
    /builtin_delete_forbidden/u,
  );
});

test("custom styles have deterministic create, update and delete operations", () => {
  const created = createTextEditorCustomStyle(defaultTextEditorStyleLibrary(), {
    blockType: "bullet",
    fontSize: "20px",
  });

  assert.equal(created.style.id, "custom-1");
  assert.equal(created.style.name, "自定义样式 1");
  assert.equal(created.style.builtin, false);
  assert.equal(created.style.blockType, "bullet");
  assert.equal(created.style.fontSize, "20px");

  const updated = updateTextEditorStyle(created.styles, {
    ...created.style,
    name: "项目重点",
    blockType: "number",
    color: "#112233",
  });
  assert.equal(requireStyle(updated, "custom-1").name, "项目重点");
  assert.equal(requireStyle(updated, "custom-1").blockType, "number");
  assert.deepEqual(
    deleteTextEditorStyle(updated, "custom-1"),
    defaultTextEditorStyleLibrary(),
  );
  assert.deepEqual(deleteTextEditorStyle(updated, "custom-missing"), updated);
  assert.throws(
    () =>
      updateTextEditorStyle(updated, {
        ...created.style,
        id: "custom-missing",
      }),
    /style\.not_found/u,
  );
});

test("normalization caps custom styles and create enforces the same limit", () => {
  const untrusted = Array.from(
    { length: TEXT_EDITOR_CUSTOM_STYLE_LIMIT + 8 },
    (_, index) => ({
      id: `custom-${index + 1}`,
      name: `样式 ${index + 1}`,
      blockType: "paragraph",
      textFormat: index,
      fontFamily: "",
      fontSize: index % 2 === 0 ? "7px" : "97px",
      color: "#000000",
      alignment: "left",
      indent: index,
    }),
  );
  const normalized = normalizeTextEditorStyleLibrary(untrusted);

  assert.equal(
    normalized.filter((style) => !style.builtin).length,
    TEXT_EDITOR_CUSTOM_STYLE_LIMIT,
  );
  assert.ok(
    normalized.every(
      (style) =>
        style.textFormat >= 0 &&
        style.textFormat <= 31 &&
        style.indent >= 0 &&
        style.indent <= 10,
    ),
  );
  assert.throws(
    () => createTextEditorCustomStyle(normalized),
    /style\.custom_limit/u,
  );
});

function requireStyle(
  styles: ReadonlyArray<TextEditorSavedStyle>,
  id: string,
): TextEditorSavedStyle {
  const style = styles.find((candidate) => candidate.id === id);
  assert.ok(style, `missing style ${id}`);
  return style;
}
