import assert from "node:assert/strict";
import test from "node:test";

import {
  DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES,
  DOCUMENT_READER_FORMATS,
  DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  detectDocumentReaderFormat,
  documentReaderPickerExtensions,
  documentReaderSourceLimitForName,
  selectDocumentReaderFormats,
} from "../src/tools/document-reader/document-reader-formats.js";

const ascii = (value: string) => new TextEncoder().encode(value);

test("reader format registry is selectable and picker-compatible", () => {
  const ids = DOCUMENT_READER_FORMATS.map((format) => format.id);
  assert.equal(new Set(ids).size, ids.length);

  const allExtensions = documentReaderPickerExtensions();
  assert.deepEqual(allExtensions, [...allExtensions].sort());
  assert.ok(allExtensions.length <= 32);
  for (const excluded of ["heic", "iff", "raw", "svg", "tiff"]) {
    assert.equal(allExtensions.includes(excluded), false);
  }

  const selected = selectDocumentReaderFormats(["pdf", "image"]);
  assert.deepEqual([...selected], ["pdf", "image"]);
  assert.deepEqual(documentReaderPickerExtensions(selected), [
    "apng",
    "avif",
    "bmp",
    "gif",
    "ico",
    "jpeg",
    "jpg",
    "pdf",
    "png",
    "webp",
  ]);
});

test("reader source limits keep ordinary formats at 32 MiB", () => {
  assert.equal(
    documentReaderSourceLimitForName("book.pdf"),
    DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  );
  assert.equal(
    documentReaderSourceLimitForName("book.epub"),
    DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  );
  assert.equal(
    documentReaderSourceLimitForName("book.cbz"),
    DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  );
  assert.equal(
    documentReaderSourceLimitForName("book.zip"),
    DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  );
  assert.equal(
    documentReaderSourceLimitForName("book.docx"),
    DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES,
  );
  assert.equal(DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES, 500 * 1024 * 1024 - 1);
});

test("reader detects office, MOBI, and supported raster signatures", () => {
  const ole = Uint8Array.from([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]);
  const zip = Uint8Array.from([0x50, 0x4b, 0x03, 0x04]);
  const png = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const mobi = new Uint8Array(68);
  mobi.set(ascii("BOOKMOBI"), 60);

  assert.equal(detectDocumentReaderFormat("old.doc", "", ole), "legacy_doc");
  assert.equal(detectDocumentReaderFormat("old.wps", "", ole), "legacy_wps");
  assert.equal(detectDocumentReaderFormat("new.docx", "", zip), "docx");
  assert.equal(detectDocumentReaderFormat("new.wps", "", zip), "wps_ooxml");
  assert.equal(detectDocumentReaderFormat("book.mobi", "", mobi), "mobi");
  assert.equal(detectDocumentReaderFormat("page.png", "", png), "image");
});

test("reader rejects excluded image payloads even under a supported name", () => {
  const heic = new Uint8Array(20);
  heic.set(ascii("ftyp"), 4);
  heic.set(ascii("heic"), 8);
  assert.throws(() => detectDocumentReaderFormat("renamed.avif", "", heic));
  assert.throws(() =>
    detectDocumentReaderFormat(
      "image.svg",
      "image/svg+xml",
      ascii("<svg></svg>"),
    ),
  );

  const compatibleAvif = new Uint8Array(20);
  compatibleAvif.set(ascii("ftyp"), 4);
  compatibleAvif.set(ascii("mif1"), 8);
  compatibleAvif.set(ascii("avif"), 16);
  assert.equal(
    detectDocumentReaderFormat("image.avif", "", compatibleAvif),
    "image",
  );
});
