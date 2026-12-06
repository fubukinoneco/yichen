import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  TextEditorConfiguration,
  TextEditorContent,
} from "../../../.tmp/yichen-contracts/index.js";
import { TextEditorTool } from "../src/tools/text-editor/text-editor.js";

function render(
  configuration: TextEditorConfiguration,
  initialContent: TextEditorContent,
): string {
  return renderToStaticMarkup(
    <TextEditorTool
      configuration={configuration}
      initialContent={initialContent}
      label="正文"
      onContentChange={() => undefined}
    />,
  );
}

test("plain text uses the lightweight standard source editor", () => {
  const html = render(
    {
      contract_version: 2,
      editor_id: "plain-01",
      format: "plain_text",
      read_only: false,
      enabled_features: ["selection", "undo_redo"],
      max_content_bytes: 65_536,
    },
    { format: "plain_text", text: "hello", rich_document: null },
  );
  assert.match(html, /data-format="plain_text"/);
  assert.match(html, /<textarea/);
  assert.doesNotMatch(html, /contenteditable/);
});

test("rich text is rendered by the registered Lexical adapter", () => {
  const html = render(
    {
      contract_version: 2,
      editor_id: "rich-01",
      format: "rich_text",
      read_only: false,
      enabled_features: ["selection", "undo_redo", "rich_text_formatting"],
      max_content_bytes: 65_536,
    },
    {
      format: "rich_text",
      text: "",
      rich_document: {
        root: {
          children: [
            {
              children: [],
              direction: null,
              format: "",
              indent: 0,
              type: "paragraph",
              version: 1,
              textFormat: 0,
              textStyle: "",
            },
          ],
          direction: null,
          format: "",
          indent: 0,
          type: "root",
          version: 1,
        },
      },
    },
  );
  assert.match(html, /data-format="rich_text"/);
  assert.match(html, /contentEditable="true"/);
  assert.match(html, /aria-label="正文"/);
});

test("rich editor exposes the complete independent formatting and media surface", () => {
  const html = render(
    {
      contract_version: 2,
      editor_id: "rich-complete-01",
      format: "rich_text",
      read_only: false,
      enabled_features: [
        "selection",
        "undo_redo",
        "rich_text_formatting",
        "inline_code",
        "link",
        "list",
        "code_block",
        "table",
        "media_image",
        "media_gif",
        "media_audio",
        "media_video",
      ],
      max_content_bytes: 8_388_608,
    },
    richDocument(),
  );
  for (const label of [
    "样式",
    "将选区格式保存到当前样式",
    "编辑样式",
    "撤销",
    "重做",
    "字体",
    "字号",
    "文字颜色",
    "清除文字颜色",
    "粗体",
    "斜体",
    "下划线",
    "删除线",
    "行内代码",
    "段落结构",
    "左对齐",
    "居中对齐",
    "右对齐",
    "两端对齐",
    "减少缩进",
    "增加缩进",
    "链接",
    "无序列表",
    "有序列表",
    "插入表格",
    "插入图片",
    "插入 GIF",
    "插入音频",
    "插入视频",
  ]) {
    assert.match(html, new RegExp(`aria-label="${label}"`));
  }
  assert.ok(
    html.indexOf('aria-label="样式"') < html.indexOf('aria-label="撤销"'),
    "named style controls must remain at the far left of the toolbar",
  );
  assert.match(html, /accept="image\/gif,.gif"/);
  assert.match(html, /accept="audio\/\*"/);
  assert.match(html, /accept="video\/\*"/);
});

test("shared editor restores italic synthesis and explicit document colors", () => {
  const editorCss = readFileSync(
    "apps/yichen-desktop-ui/src/tools/text-editor/text-editor.css",
    "utf8",
  );

  assert.match(editorCss, /font-synthesis:\s*weight style;/u);
  assert.match(editorCss, /--standard-editor-document-background:\s*#fff;/u);
  assert.match(
    editorCss,
    /\.standard-text-editor \.standard-rich-content\s*\{[^}]*background:\s*var\(--standard-editor-document-background\);[^}]*color:\s*var\(--standard-editor-document-color\);/su,
  );
});

test("source and rich focus targets remain keyboard reachable", () => {
  const source = render(
    {
      contract_version: 2,
      editor_id: "focus-source-01",
      format: "plain_text",
      read_only: false,
      enabled_features: ["selection", "undo_redo"],
      max_content_bytes: 65_536,
    },
    { format: "plain_text", text: "focus", rich_document: null },
  );
  assert.match(source, /<textarea[^>]+aria-label="正文"/);
  assert.doesNotMatch(source, /<textarea[^>]+tabindex="-1"/);

  const rich = render(
    {
      contract_version: 2,
      editor_id: "focus-rich-01",
      format: "rich_text",
      read_only: false,
      enabled_features: ["selection"],
      max_content_bytes: 65_536,
    },
    richDocument(),
  );
  assert.match(rich, /contentEditable="true"/);
  assert.match(rich, /role="textbox"/);
});

function richDocument(): TextEditorContent {
  return {
    format: "rich_text",
    text: "",
    rich_document: {
      root: {
        children: [
          {
            children: [],
            direction: null,
            format: "",
            indent: 0,
            type: "paragraph",
            version: 1,
            textFormat: 0,
            textStyle: "",
          },
        ],
        direction: null,
        format: "",
        indent: 0,
        type: "root",
        version: 1,
      },
    },
  };
}
