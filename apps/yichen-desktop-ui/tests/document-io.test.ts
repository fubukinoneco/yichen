import assert from "node:assert/strict";
import test from "node:test";

import {
  DocumentIoError,
  exportDocument,
  exportRichDocument,
  importDocumentBytes,
  type SafeRichDocument,
} from "../src/tools/document-io/index.js";
import {
  safeDocumentStyleProperty,
  sanitizeDocumentClassNames,
} from "../src/tools/document-io/safe-document-style.js";

function testSanitizer(html: string): string {
  return html
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "")
    .replace(/\son\w+=(?:"[^"]*"|'[^']*')/gi, "")
    .replace(/javascript:/gi, "");
}

const options = { sanitizeHtml: testSanitizer } as const;

test("document style preservation accepts only bounded non-active properties", () => {
  assert.equal(safeDocumentStyleProperty("text-align", "center"), true);
  assert.equal(safeDocumentStyleProperty("color", "rgb(12, 34, 56)"), true);
  assert.equal(safeDocumentStyleProperty("position", "fixed"), false);
  assert.equal(
    safeDocumentStyleProperty("background-color", "url(https://example.com/a)"),
    false,
  );
  assert.equal(safeDocumentStyleProperty("width", "var(--secret)"), false);
  assert.equal(
    sanitizeDocumentClassNames("host-global yc-doc-caption yc-doc-caption"),
    "yc-doc-caption",
  );
});

test("TXT import handles UTF-16 BOM and emits safe paragraph HTML", async () => {
  const source = "First line\r\nSecond line";
  const encoded = new Uint8Array(2 + source.length * 2);
  encoded.set([0xff, 0xfe]);
  for (let index = 0; index < source.length; index += 1) {
    const value = source.charCodeAt(index);
    encoded[2 + index * 2] = value & 0xff;
    encoded[3 + index * 2] = value >> 8;
  }

  const document = await importDocumentBytes(
    { name: "entry.txt", bytes: encoded },
    options,
  );

  assert.equal(document.sourceFormat, "plain_text");
  assert.equal(document.fidelity, "exact_text");
  assert.equal(document.text, "First line\nSecond line");
  assert.equal(document.sourceText, source);
  assert.equal(document.html, "<p>First line<br>Second line</p>");
});

test("an empty text draft remains a valid editable document", async () => {
  const document = await importDocumentBytes(
    { name: "empty.txt", bytes: new Uint8Array() },
    options,
  );
  assert.equal(document.text, "");
  assert.equal(document.html, "<p></p>");
});

test("TXT import falls back to GB18030 without guessing a binary format", async () => {
  const document = await importDocumentBytes(
    { name: "chinese.txt", bytes: Uint8Array.from([0xc4, 0xe3, 0xba, 0xc3]) },
    options,
  );

  assert.equal(document.text, "你好");
  assert.equal(document.warnings[0]?.code, "encoding_fallback");
});

test("HTML and Markdown imports pass rendered HTML through the sanitizer", async () => {
  let sanitized = 0;
  const sanitizeHtml = (html: string): string => {
    sanitized += 1;
    return testSanitizer(html);
  };
  const html = await importDocumentBytes(
    {
      name: "unsafe.html",
      bytes: new TextEncoder().encode(
        '<h1>Title</h1><img src="x" onerror="bad()"><script>bad()</script>',
      ),
    },
    { sanitizeHtml },
  );
  const markdown = await importDocumentBytes(
    {
      name: "entry.md",
      bytes: new TextEncoder().encode("# Heading\n\n**strong**"),
    },
    { sanitizeHtml },
  );

  assert.equal(sanitized, 2);
  assert.equal(html.html.includes("script"), false);
  assert.equal(html.sourceText?.includes("<script>bad()</script>"), true);
  assert.equal(html.html.includes("onerror"), false);
  assert.match(markdown.html, /<h1>Heading<\/h1>/);
  assert.match(markdown.html, /<strong>strong<\/strong>/);
  assert.equal(markdown.sourceText, "# Heading\n\n**strong**");
});

test("Markdown source editing round-trips without rendering away syntax", async () => {
  const source = "# Heading\n\n- [x] kept\n\n<div>literal</div>";
  const document = await importDocumentBytes(
    { name: "entry.md", bytes: new TextEncoder().encode(source) },
    options,
  );

  const exported = exportRichDocument(document, "markdown", options);
  assert.equal(new TextDecoder().decode(exported.bytes), source);
});

test("OOXML-based WPS is detected by its ZIP container before conversion", async () => {
  await assert.rejects(
    importDocumentBytes(
      {
        name: "entry.wps",
        bytes: Uint8Array.from([0x50, 0x4b, 0x03, 0x04, 0, 0, 0, 0]),
      },
      options,
    ),
    (error: unknown) => {
      assert.ok(error instanceof DocumentIoError);
      assert.equal(error.code, "conversion_failed");
      assert.equal(error.sourceFormat, "wps_ooxml");
      return true;
    },
  );
});

test("legacy OLE documents recover credible UTF-16 text or request a converter", async () => {
  const oleHeader = [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
  const readable = "Recovered legacy document body";
  const bytes = new Uint8Array(oleHeader.length + 16 + readable.length * 2 + 2);
  bytes.set(oleHeader);
  for (let index = 0; index < readable.length; index += 1) {
    const offset = oleHeader.length + 16 + index * 2;
    bytes[offset] = readable.charCodeAt(index);
  }
  const recovered = await importDocumentBytes(
    { name: "legacy.doc", bytes },
    options,
  );
  assert.equal(recovered.fidelity, "plain_text_recovery");
  assert.equal(recovered.text, readable);
  assert.equal(recovered.warnings.at(-1)?.code, "legacy_text_recovery");

  await assert.rejects(
    importDocumentBytes(
      { name: "unreadable.wps", bytes: Uint8Array.from(oleHeader) },
      options,
    ),
    (error: unknown) => {
      assert.ok(error instanceof DocumentIoError);
      assert.deepEqual(error.toJSON(), {
        code: "converter_required",
        message:
          "This legacy binary document needs an installed DOC/WPS converter.",
        sourceFormat: "legacy_wps",
        recoverable: true,
      });
      return true;
    },
  );
});

test("exports return bytes and never open a picker or write a path", () => {
  const document: SafeRichDocument = {
    contractVersion: 1,
    html: "<h1>Title</h1><p><strong>Body</strong></p>",
    text: "Title\nBody",
    sourceFormat: "html",
    fidelity: "sanitized_structure",
    warnings: [],
  };

  const markdown = exportRichDocument(document, "markdown", options);
  const html = exportRichDocument(document, "html", options);
  const text = exportRichDocument(document, "plain_text", options);

  assert.match(new TextDecoder().decode(markdown.bytes), /^# Title/m);
  assert.match(new TextDecoder().decode(markdown.bytes), /\*\*Body\*\*/);
  assert.match(new TextDecoder().decode(html.bytes), /^<!doctype html>/);
  assert.equal(new TextDecoder().decode(text.bytes), "Title\nBody");
  assert.equal(markdown.fileExtension, "md");
  assert.equal("path" in markdown, false);
});

test("DOCX export creates a portable OOXML package that can be imported again", async () => {
  const document: SafeRichDocument = {
    contractVersion: 1,
    html: "<h1>Portable title</h1><p><strong>Portable body</strong></p>",
    text: "Portable title\nPortable body",
    sourceFormat: "html",
    fidelity: "sanitized_structure",
    warnings: [],
  };

  const exported = await exportDocument(document, "docx", options);
  assert.equal(exported.fileExtension, "docx");
  assert.deepEqual([...exported.bytes.slice(0, 4)], [0x50, 0x4b, 0x03, 0x04]);
  const imported = await importDocumentBytes(
    { name: "roundtrip.docx", bytes: exported.bytes },
    options,
  );
  assert.match(imported.text, /Portable title/);
  assert.match(imported.text, /Portable body/);
  const renamed = await importDocumentBytes({ name: "not-a-docx-suffix.bin", bytes: exported.bytes }, options);
  assert.equal(renamed.sourceFormat, "docx");
  assert.match(renamed.text, /Portable title/);

  const macroNamed = await importDocumentBytes(
    { name: "roundtrip.docm", bytes: exported.bytes },
    options,
  );
  assert.equal(
    macroNamed.warnings.some((warning) =>
      /macros were not executed/iu.test(warning.message),
    ),
    true,
  );
});

test("size limits and cancellation fail with structured errors", async () => {
  await assert.rejects(
    importDocumentBytes(
      { name: "entry.txt", bytes: new Uint8Array(5) },
      { ...options, maxInputBytes: 4 },
    ),
    (error: unknown) =>
      error instanceof DocumentIoError && error.code === "file_too_large",
  );

  const controller = new AbortController();
  controller.abort("test");
  await assert.rejects(
    importDocumentBytes(
      { name: "entry.txt", bytes: new TextEncoder().encode("text") },
      { ...options, signal: controller.signal },
    ),
    (error: unknown) =>
      error instanceof DocumentIoError && error.code === "aborted",
  );
});
