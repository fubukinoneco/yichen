import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import JSZip from "jszip";
import { readPreparedSource, validatePreparedSource, MAX_PREPARED_SOURCE_BYTES } from "../../../../components/system/yichen.research_reader/frontend/source-reader.js";
import type { PreparedReadingSource } from "../../../../components/system/yichen.research_reader/frontend/source-reader.js";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { resolveSourceSpan } from "../../../../components/system/yichen.research_reader/frontend/domain/selectors.js";
import { requireStandardDocumentReaderTool } from "../../src/tools/standard-tools/document-reader.js";
import { MAX_PDF_TEXT_GEOMETRY_RUNS, pdfTextExtraction, pdfTextGeometry } from "../../src/tools/document-reader/document-reader-text-extraction.js";
import { parseReadingFile, serializeReadingFile } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { createSession } from "../../../../components/system/yichen.research_reader/frontend/domain/player.js";
import { validatePackage, validSourceReaderLocation } from "../../../../components/system/yichen.research_reader/frontend/domain/validation.js";

const encode = (text: string) => new TextEncoder().encode(text);
const control = () => ({ signal: new AbortController().signal, progress: () => {} });

function textPdf(pageTexts: readonly string[]): Uint8Array {
  const objects = ["", "", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"];
  const pageIds: number[] = [];
  for (const text of pageTexts) {
    const pageId = objects.length + 1, contentId = pageId + 1;
    pageIds.push(pageId);
    objects.push(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 3 0 R >> >> /Contents ${contentId} 0 R >>`);
    const content = `BT /F1 12 Tf 20 100 Td (${text}) Tj ET`;
    objects.push(`<< /Length ${encode(content).byteLength} >>\nstream\n${content}\nendstream`);
  }
  const outlineId = objects.length + 1;
  objects.push(`<< /Type /Outlines /First ${outlineId + 1} 0 R /Last ${outlineId + 2} 0 R /Count 2 >>`);
  objects.push(`<< /Title (Introduction) /Parent ${outlineId} 0 R /Dest [${pageIds.at(0)} 0 R /Fit] /Next ${outlineId + 2} 0 R >>`);
  objects.push(`<< /Title (Methods) /Parent ${outlineId} 0 R /Dest [${pageIds.at(-1)} 0 R /Fit] /Prev ${outlineId + 1} 0 R >>`);
  objects[0] = `<< /Type /Catalog /Pages 2 0 R /Outlines ${outlineId} 0 R >>`;
  objects[1] = `<< /Type /Pages /Kids [${pageIds.map(id => `${id} 0 R`).join(" ")}] /Count ${pageIds.length} >>`;
  let body = "%PDF-1.4\n";
  const offsets = [0];
  for (const [index, object] of objects.entries()) {
    offsets.push(encode(body).byteLength);
    body += `${index + 1} 0 obj\n${object}\nendobj\n`;
  }
  const xref = encode(body).byteLength;
  body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets.slice(1)) body += `${String(offset).padStart(10, "0")} 00000 n \n`;
  return encode(`${body}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`);
}

test("source preparation uses the real shared text reader and preserves exact frozen text", async () => {
  const phases: string[] = [];
  const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "course.txt", new TextEncoder().encode("First paragraph.\n\n第二段 😀"), {
    signal: new AbortController().signal, progress: value => { phases.push(value.state); },
  });
  assert.equal(prepared.format, "plain_text"); assert.equal(prepared.source.synthetic, false);
  assert.match(prepared.fingerprint, /^[0-9a-f]{64}$/u);
  assert.equal(prepared.source.version, `v-${prepared.fingerprint}`);
  assert.equal(prepared.source.blocks.map(block => block.text).join("\n\n"), "First paragraph.\n\n第二段 😀");
  assert.deepEqual(prepared.source.spans.map(span => [span.blockId, span.start, span.end, span.exactQuote]), [
    ["source-block-1", 0, 16, "First paragraph."], ["source-block-2", 0, 5, "第二段 😀"],
  ]);
  assert.deepEqual(prepared.readerMetadata?.blockLocations, [
    { blockId: "source-block-1", anchor: { version: 1, kind: "section", index: 0 }, start: 0, end: 16 },
    { blockId: "source-block-2", anchor: { version: 1, kind: "section", index: 0 }, start: 18, end: 23 },
  ]);
  assert.ok(phases.includes("succeeded")); assert.deepEqual(validatePreparedSource(prepared), prepared);
  assert.throws(() => validatePreparedSource({ ...prepared, fingerprint: "changed" }), /saved_invalid/);
});

test("reader coordinates follow extracted text, not UTF-16 positions or original file bytes", async () => {
  const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "unicode.txt", encode("甲😀\0\r\n\r\n乙e\u0301"), control());
  assert.equal(prepared.readerMetadata?.coordinateSpace, "document_reader_text_codepoints");
  assert.deepEqual(prepared.source.blocks.map(block => block.text), ["甲😀", "乙e\u0301"]);
  assert.deepEqual(prepared.readerMetadata?.blockLocations.map(location => [location.start, location.end]), [[0, 2], [4, 7]]);
  const pkg = createDemoPackage(); pkg.sources = [prepared.source];
  for (const span of prepared.source.spans) assert.equal(resolveSourceSpan(pkg, span.id)?.text, span.exactQuote);
  assert.deepEqual(validatePreparedSource(JSON.parse(JSON.stringify(prepared))), prepared);
});

test("preset quotations are bounded true anchors, not a claim to cover the full paragraph", async () => {
  const text = "😀".repeat(160);
  const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "bounded-quotes.txt", encode(text), control());
  assert.equal(prepared.source.blocks.at(0)?.text, text);
  assert.equal(prepared.source.spans.at(0)?.end, 64);
  assert.equal(prepared.source.spans.at(0)?.exactQuote, "😀".repeat(64));
  assert.equal(prepared.source.spans.at(0)?.suffix, "😀".repeat(64));
  assert.equal(prepared.readerMetadata?.blockLocations.at(0)?.end, 160);
  const nearLimit = await readPreparedSource(requireStandardDocumentReaderTool(), "near-limit.txt", encode("x".repeat(MAX_PREPARED_SOURCE_BYTES)), control());
  assert.equal(nearLimit.source.blocks.reduce((sum, block) => sum + block.text.length, 0), MAX_PREPARED_SOURCE_BYTES);
  assert.deepEqual(validatePreparedSource(nearLimit), nearLimit);
});

test("real text PDF preparation retains reader TOC and page anchors without inventing PDF bounding boxes", async () => {
  const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "chapters.pdf", textPdf(["Intro text", "", "Methods text"]), control());
  assert.equal(prepared.format, "pdf");
  assert.deepEqual(prepared.readerMetadata?.outline, [
    { anchor: { version: 1, kind: "page", index: 0 }, label: "Introduction", level: 1 },
    { anchor: { version: 1, kind: "page", index: 2 }, label: "Methods", level: 1 },
  ]);
  assert.deepEqual(prepared.source.blocks.map(block => [block.page, block.section, block.quality]), [
    [1, "第 1 页", "text"], [2, "第 2 页", "unreadable"], [3, "第 3 页", "text"],
  ]);
  assert.deepEqual(prepared.readerMetadata?.blockLocations.map(location => location.anchor), [
    { version: 1, kind: "page", index: 0 }, { version: 1, kind: "page", index: 1 }, { version: 1, kind: "page", index: 2 },
  ]);
  assert.deepEqual(prepared.source.spans.map(span => span.blockId), ["source-block-1", "source-block-3"]);
  assert.equal(prepared.warnings.length, 1); assert.match(prepared.warnings[0]!, /OCR/);
  const extraction = prepared.source.blocks[0]!.readerLocation!.extraction!;
  assert.equal(extraction.kind, "pdf");
  if (extraction.kind === "pdf") {
    assert.equal(extraction.pageIndex, 0); assert.equal(extraction.complete, true);
    assert.deepEqual(extraction.runs.map(run => [run.start, run.end]), [[0, 10]]);
    assert.deepEqual(extraction.runs[0]!.geometry!.transform, [12, 0, 0, 12, 20, 100]);
    assert.equal(extraction.runs[0]!.geometry!.height, 12);
    assert.ok(extraction.runs[0]!.geometry!.width > 0);
    assert.equal("bbox" in extraction.runs[0]!, false); assert.equal("byteOffset" in extraction, false);
    const invalid = structuredClone(prepared);
    const badExtraction = invalid.source.blocks[0]!.readerLocation!.extraction!;
    if (badExtraction.kind === "pdf") Object.assign(badExtraction.runs[0]!, { end: 1000 });
    assert.throws(() => validatePreparedSource(invalid), /saved_invalid/);
  }
  const session = await requireStandardDocumentReaderTool().open({ operation: "open", source_name: "chapters.pdf", source_bytes: textPdf(["Intro text", "", "Methods text"]), mime_type: null });
  try {
    assert.equal((await session.read({ version: 1, kind: "page", index: 0 })).text, "Intro text");
    assert.deepEqual((await session.search("Methods")).map(match => [match.anchor.index, match.matchStart, match.matchLength]), [[2, 0, 7]]);
  } finally { await session.dispose(); }
  assert.deepEqual(validatePreparedSource(prepared), prepared);
});

test("real EPUB sections preserve original spine identity across skipped entries and section splitting", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><html><body></body></html>");
  const descriptors = new Map(["window", "DOMParser"].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  Object.defineProperty(globalThis, "window", { configurable: true, value: dom.window });
  Object.defineProperty(globalThis, "DOMParser", { configurable: true, value: dom.window.DOMParser });
  try {
    const zip = new JSZip();
    zip.file("mimetype", "application/epub+zip");
    zip.file("META-INF/container.xml", '<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/book.opf" media-type="application/oebps-package+xml"/></rootfiles></container>');
    zip.file("OEBPS/book.opf", '<package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest><item id="first" href="first.xhtml" media-type="application/xhtml+xml"/><item id="second" href="second.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="first" linear="no"/><itemref idref="second"/><itemref idref="first"/></spine></package>');
    zip.file("OEBPS/first.xhtml", "<html><body><h1>First chapter</h1><p>First content</p></body></html>");
    zip.file("OEBPS/second.xhtml", `<html><body><h1>Second chapter</h1><p>${"x".repeat(65_000)}</p></body></html>`);
    const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "ordered.epub", await zip.generateAsync({ type: "uint8array" }), control());
    assert.equal(prepared.format, "epub"); assert.equal(prepared.pageCount, 3);
    assert.deepEqual(prepared.readerMetadata?.blockLocations.map(location => location.anchor), [
      { version: 1, kind: "section", index: 0 }, { version: 1, kind: "section", index: 1 }, { version: 1, kind: "section", index: 2 },
    ]);
    assert.equal(prepared.readerMetadata?.outline.at(0)?.label, "Second chapter");
    assert.equal(prepared.readerMetadata?.outline.at(2)?.label, "First chapter");
    assert.equal(prepared.source.blocks.at(2)?.page, null);
    assert.match(prepared.source.blocks.at(2)?.text ?? "", /First content/);
    assert.deepEqual(prepared.source.blocks.map(block => {
      const extraction = block.readerLocation?.extraction;
      return extraction?.kind === "epub" ? [extraction.spineIndex, extraction.idref, extraction.href, extraction.sectionIndex] : null;
    }), [[1, "second", "OEBPS/second.xhtml", 0], [1, "second", "OEBPS/second.xhtml", 1], [2, "first", "OEBPS/first.xhtml", 0]]);
    assert.deepEqual(Object.keys(prepared.readerMetadata!).sort(), ["blockLocations", "coordinateSpace", "outline"]);
    assert.deepEqual(validatePreparedSource(prepared), prepared);
  } finally {
    for (const [key, descriptor] of descriptors) if (descriptor === undefined) Reflect.deleteProperty(globalThis, key); else Object.defineProperty(globalThis, key, descriptor);
    dom.window.close();
  }
});

test("PDF normalized codepoint runs preserve whole-item geometry without byte or glyph claims", () => {
  const geometry = pdfTextGeometry({ transform: [0, 12, -12, 0, 100, 20], width: 30, height: 12 });
  const raw = "  甲😀  e\u0301 \n  ﬁ  ";
  const extraction = pdfTextExtraction(raw, [
    { itemIndex: 0, start: 0, end: 7, geometry },
    { itemIndex: 2, start: 7, end: raw.length, geometry: null },
  ], 3, false);
  assert.equal(extraction.kind, "pdf");
  if (extraction.kind !== "pdf") throw new Error("wrong extraction");
  assert.deepEqual(extraction.runs.map(run => [run.itemIndex, run.start, run.end]), [[0, 0, 3], [2, 3, 7]]);
  assert.deepEqual(extraction.runs[0]!.geometry, geometry); assert.equal(extraction.complete, false);
  assert.equal(pdfTextGeometry({ transform: [1, 0, 0, 1, NaN, 0], width: 10, height: 12 }), null);
  const bounded = pdfTextExtraction("x".repeat(MAX_PDF_TEXT_GEOMETRY_RUNS + 1), Array.from({ length: MAX_PDF_TEXT_GEOMETRY_RUNS + 1 }, (_, i) =>
    ({ itemIndex: i, start: i, end: i + 1, geometry })), 0, true);
  if (bounded.kind !== "pdf") throw new Error("wrong extraction");
  assert.equal(bounded.complete, true); assert.equal(bounded.mappingComplete, false);
  assert.equal(bounded.runs.length, MAX_PDF_TEXT_GEOMETRY_RUNS);
});

test("optional block locations survive complete package export/reopen and reject forged ranges", async () => {
  const pkg = createDemoPackage(), block = pkg.sources[0]!.blocks[0]!;
  block.readerLocation = { version: 1, coordinateSpace: "document_reader_text_codepoints", anchor: { version: 1, kind: "section", index: 0 },
    start: 0, end: Array.from(block.text).length, extraction: { version: 1, coordinateSpace: "unicode_code_points", rangeConvention: "half_open",
      kind: "epub", normalizationVersion: "sanitized-markup-text-v1", spineIndex: 4, idref: "fixture", href: "book/chapter.xhtml", sectionIndex: 0 } };
  assert.equal(validatePackage(pkg).valid, true);
  const reopened = parseReadingFile(serializeReadingFile({ package: pkg, session: createSession(pkg), page: "source" }));
  assert.deepEqual(reopened.package.sources[0]!.blocks[0]!.readerLocation, block.readerLocation);
  block.readerLocation.end += 1;
  assert.equal(validSourceReaderLocation(block), false);
  assert.throws(() => parseReadingFile(JSON.stringify(pkg)));
  block.readerLocation.end -= 1;
  if (block.readerLocation.extraction?.kind === "epub") Object.assign(block.readerLocation.extraction, { href: "../escape.xhtml" });
  assert.equal(validSourceReaderLocation(block), false);
  delete block.readerLocation;
  const legacy = parseReadingFile(JSON.stringify(pkg));
  assert.equal(legacy.package.sources[0]!.blocks[0]!.readerLocation, undefined);
});

test("EPUB path schema preserves the original bounded package-path contract", () => {
  const block = createDemoPackage().sources[0]!.blocks[0]!;
  block.readerLocation = { version: 1, coordinateSpace: "document_reader_text_codepoints", anchor: { version: 1, kind: "section", index: 0 },
    start: 0, end: Array.from(block.text).length, extraction: { version: 1, coordinateSpace: "unicode_code_points", rangeConvention: "half_open",
      kind: "epub", normalizationVersion: "sanitized-markup-text-v1", spineIndex: 0, idref: "fixture", href: "chapter.xhtml", sectionIndex: 0 } };
  const originalContract = (value: string) => value.length > 0 && value.length <= 512 &&
    !/[\u0000-\u001f\u007f\\]/u.test(value) && !value.startsWith("/") &&
    !value.split("/").some(part => part === ".." || part === "." || !part);
  const segments = ["", ".", "..", "...", "chapter.xhtml", "章😀", "a b", "a\\b", "a\n", "a\0", "a\u007f", "a\u2028b", "a\u2029b"];
  const samples = [...segments, ...segments.flatMap(left => segments.map(right => `${left}/${right}`)),
    "x".repeat(512), "x".repeat(513), "😀".repeat(256), "😀".repeat(256) + "x"];
  for (const value of samples) {
    Object.assign(block.readerLocation.extraction!, { href: value });
    assert.equal(validSourceReaderLocation(block), originalContract(value), JSON.stringify(value));
  }
});

test("saved source metadata and preset quotes reject broken provenance while legacy unmapped snapshots remain unchanged", async () => {
  const prepared = await readPreparedSource(requireStandardDocumentReaderTool(), "validate.txt", encode("first\n\nsecond"), control());
  const invalid: Array<(value: PreparedReadingSource) => void> = [
    value => { value.source.spans[0]!.sourceVersion = "wrong"; },
    value => { value.source.spans[0]!.exactQuote = "wrong"; },
    value => { value.source.spans[0]!.end += 1; },
    value => { value.source.spans[0]!.suffix = "wrong"; },
    value => { value.source.spans.push(structuredClone(value.source.spans[0]!)); },
    value => { Object.assign(value.readerMetadata!.blockLocations[0]!.anchor, { index: 1 }); },
    value => { Object.assign(value.readerMetadata!.blockLocations[1]!, { blockId: "unknown" }); },
    value => { Object.assign(value.readerMetadata!.blockLocations[1]!, { start: 0 }); },
    value => { Object.assign(value.readerMetadata!.blockLocations[1]!, { end: 8 }); },
    value => { Object.assign(value.readerMetadata!, { coordinateSpace: "raw_bytes" }); },
    value => { Object.assign(value.readerMetadata!, { spine: [] }); },
    value => { Object.assign(value.readerMetadata!.outline[0]!, { level: -1 }); },
    value => { Object.assign(value.readerMetadata!.outline[0]!.anchor, { kind: "page" }); },
  ];
  for (const mutate of invalid) { const value = structuredClone(prepared); mutate(value); assert.throws(() => validatePreparedSource(value), /saved_invalid/); }
  const { readerMetadata: _metadata, ...legacy } = structuredClone(prepared);
  legacy.source.spans = [];
  assert.deepEqual(validatePreparedSource(legacy), legacy);
});

test("the source adapter explicitly rejects a scanned PDF without OCR and disposes its reader", async () => {
  const host = requireStandardDocumentReaderTool(); let disposed = false;
  const adapter = { ...host, openTracked: (...args: Parameters<typeof host.openTracked>) => {
    const task = host.openTracked(...args);
    return { ...task, result: task.result.then(session => new Proxy(session, { get(target, key) {
      if (key === "snapshot") return () => ({ ...target.snapshot(), format: "pdf" as const, outline: [] });
      if (key === "read") return async () => ({ anchor: { version: 1, kind: "page", index: 0 }, text: "", title: "Page 1", sanitizedHtml: null });
      if (key === "dispose") return async () => { disposed = true; await target.dispose(); };
      return Reflect.get(target, key);
    } })) };
  } };
  await assert.rejects(readPreparedSource(adapter, "empty.txt", new TextEncoder().encode(" "), { signal: new AbortController().signal, progress: () => {} }), /scanned_pdf_unsupported/);
  assert.equal(disposed, true);
});

test("a mismatched reader anchor fails closed and still disposes its session", async () => {
  const host = requireStandardDocumentReaderTool(); let disposed = false;
  const adapter = { ...host, openTracked: (...args: Parameters<typeof host.openTracked>) => {
    const task = host.openTracked(...args);
    return { ...task, result: task.result.then(session => new Proxy(session, { get(target, key) {
      if (key === "read") return async () => ({ anchor: { version: 1, kind: "section", index: 1 }, text: "wrong anchor", title: null, sanitizedHtml: null });
      if (key === "dispose") return async () => { disposed = true; await target.dispose(); };
      return Reflect.get(target, key);
    } })) };
  } };
  await assert.rejects(readPreparedSource(adapter, "invalid-anchor.txt", encode("source"), control()), /invalid_reader_output/);
  assert.equal(disposed, true);
});

test("source preparation cancellation and text retention bounds fail closed", async () => {
  const host = requireStandardDocumentReaderTool();
  const control = new AbortController(); control.abort();
  await assert.rejects(readPreparedSource(host, "cancel.txt", new TextEncoder().encode("text"), { signal: control.signal, progress: () => {} }));
  await assert.rejects(readPreparedSource(host, "large.txt", new TextEncoder().encode("x".repeat(MAX_PREPARED_SOURCE_BYTES + 1)), { signal: new AbortController().signal, progress: () => {} }), /text_too_large/);
});
