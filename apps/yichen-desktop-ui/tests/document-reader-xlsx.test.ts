import assert from "node:assert/strict";
import test from "node:test";
import ExcelJS from "exceljs";
import JSZip from "jszip";
import { detectDocumentFormat, resolveDocumentCapabilities } from "../src/tools/document-capabilities/document-capabilities.js";
import { detectDocumentReaderFormat, documentReaderFormatDescriptor } from "../src/tools/document-reader/document-reader-formats.js";
import { parseXlsxReaderSections } from "../src/tools/document-reader/xlsx-reader-core.js";
import { parseXlsxInWorker } from "../src/tools/document-reader/xlsx-reader-client.js";
import { XLSX_READER_MAX_SECTION_CHARS } from "../src/tools/document-reader/xlsx-reader-contract.js";

async function workbookBytes(): Promise<Uint8Array> {
  const book = new ExcelJS.Workbook();
  const words = book.addWorksheet("Words");
  words.addRow(["Word", "Meaning", "Count"]);
  words.addRow(["alpha", { richText: [{ text: "first " }, { text: "letter" }] }, 0]);
  words.getCell("D2").value = { formula: "C2+2", result: 2 };
  words.getCell("E2").value = { text: "safe label", hyperlink: "https://invalid.example/never-fetch" };
  words.mergeCells("A4:B4");
  words.getCell("A4").value = "merged text";
  book.addWorksheet("Hidden", { state: "hidden" }).getCell("C5").value = true;
  book.addWorksheet("Empty");
  return new Uint8Array(await book.xlsx.writeBuffer());
}

test("shared XLSX reader uses actual package, sheet/cell coordinates and cached formula results", async () => {
  const source = await workbookBytes();
  const progress: number[] = [];
  const sections = await parseXlsxReaderSections("education.xlsx", source, (completed) => progress.push(completed));
  assert.deepEqual(progress, [1, 2, 3]);
  assert.deepEqual(sections.map((section) => section.title), ["Words", "Hidden [hidden]", "Empty"]);
  assert.match(sections[0]!.text, /A1\t"Word"/u);
  assert.match(sections[0]!.text, /B2\t"first letter"/u);
  assert.match(sections[0]!.text, /C2\t"0"/u);
  assert.match(sections[0]!.text, /D2\t=C2\+2\t\[cached\] "2"/u);
  assert.match(sections[0]!.text, /E2\t"safe label"/u);
  assert.doesNotMatch(sections[0]!.text, /never-fetch/u);
  assert.match(sections[0]!.text, /\[merged A4:B4\]/u);
  assert.equal(sections[0]!.text.match(/merged text/gu)?.length, 1);
  assert.match(sections[1]!.text, /C5\t"true"/u);
  assert.equal(sections[2]!.text, "");
  const capabilities = resolveDocumentCapabilities({
    detection: await detectDocumentFormat({ name: "education.xlsx", bytes: source }),
    source: { readable: true, writeAuthorized: true, actualWritable: true },
  });
  assert.equal(capabilities.actions.read.enabled, true);
  assert.equal(capabilities.actions.edit.reason, "engine_unavailable");
  assert.equal(capabilities.actions.save.enabled, false);
});

test("XLSX reader rejects renamed non-workbooks and archive expansion before ExcelJS load", async () => {
  await assert.rejects(parseXlsxReaderSections("fake.xlsx", new TextEncoder().encode("not a workbook")));
  const zip = new JSZip();
  zip.file("[Content_Types].xml", '<Types><Override ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>');
  zip.file("word/document.xml", "<document/>");
  await assert.rejects(parseXlsxReaderSections("fake.xlsx", await zip.generateAsync({ type: "uint8array" })), /xlsx_package_invalid/u);
  zip.file("word/oversized.xml", "a".repeat(16 * 1024 * 1024 + 1));
  await assert.rejects(parseXlsxReaderSections("bomb.xlsx", await zip.generateAsync({ type: "uint8array" })), /limit|large|exceed/iu);
});

test("XLSX sections stay bounded without dropping trailing cells or splitting surrogate pairs", async () => {
  const book = new ExcelJS.Workbook();
  const sheet = book.addWorksheet("Long sheet");
  for (let row = 1; row <= 100; row += 1) sheet.getCell(`A${row}`).value = "value ".repeat(150);
  sheet.getCell("A101").value = "final supplementary \u{1F642}";
  const sections = await parseXlsxReaderSections("long.xlsx", new Uint8Array(await book.xlsx.writeBuffer()));
  assert.ok(sections.length > 1);
  assert.ok(sections.every((section) => section.text.length <= XLSX_READER_MAX_SECTION_CHARS));
  assert.match(sections.at(-1)!.text, /A101\t"final supplementary \u{1F642}"/u);
  for (const section of sections) assert.doesNotMatch(section.text, /[\uD800-\uDBFF]$/u);
});

test("XLSX format registration requires a container signature and does not claim old XLS support", () => {
  const zip = Uint8Array.from([0x50, 0x4b, 0x03, 0x04]);
  assert.equal(detectDocumentReaderFormat("book.xlsx", "", zip), "xlsx");
  assert.throws(() => detectDocumentReaderFormat("book.xlsx", "", new TextEncoder().encode("fake")));
  assert.deepEqual(documentReaderFormatDescriptor("xlsx").extensions, ["xlsx"]);
  assert.equal(documentReaderFormatDescriptor("xlsx").openCost, "heavy");
});

test("XLSX worker transfers only a copy and terminates on completion, error and cancellation", async () => {
  const oldWorker = Object.getOwnPropertyDescriptor(globalThis, "Worker");
  const oldDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  const workers: FakeWorker[] = [];
  class FakeWorker {
    onmessage: ((event: { data: unknown }) => void) | null = null;
    onerror: ((event: { message: string }) => void) | null = null;
    onmessageerror: (() => void) | null = null;
    terminated = false;
    request: { sourceBytes: ArrayBuffer } | null = null;
    constructor(readonly url: URL) { workers.push(this); }
    postMessage(request: { sourceBytes: ArrayBuffer }) { this.request = request; }
    terminate() { this.terminated = true; }
  }
  Object.defineProperty(globalThis, "Worker", { configurable: true, value: FakeWorker });
  Object.defineProperty(globalThis, "document", { configurable: true, value: { baseURI: "https://local.invalid/" } });
  try {
    const bytes = new Uint8Array([1, 2, 3]);
    const complete = parseXlsxInWorker("book.xlsx", bytes, undefined, () => undefined);
    assert.notEqual(workers[0]!.request!.sourceBytes, bytes.buffer);
    assert.match(workers[0]!.url.href, /assets\/xlsx-worker.js$/u);
    workers[0]!.onmessage!({ data: { status: "complete", sections: [{ title: "Sheet", text: "A1\tvalue" }] } });
    assert.equal((await complete)[0]!.title, "Sheet");
    assert.equal(workers[0]!.terminated, true);
    const controller = new AbortController();
    const cancelled = parseXlsxInWorker("book.xlsx", bytes, controller.signal, () => undefined);
    controller.abort();
    await assert.rejects(cancelled, { name: "AbortError" });
    assert.equal(workers[1]!.terminated, true);
    const failed = parseXlsxInWorker("book.xlsx", bytes, undefined, () => undefined);
    workers[2]!.onerror!({ message: "worker failed" });
    await assert.rejects(failed, /worker failed/u);
    assert.equal(workers[2]!.terminated, true);
    const malformed = parseXlsxInWorker("book.xlsx", bytes, undefined, () => undefined);
    workers[3]!.onmessage!({ data: null });
    await assert.rejects(malformed, /invalid_response/u);
    assert.equal(workers[3]!.terminated, true);
    const oversized = parseXlsxInWorker("book.xlsx", bytes, undefined, () => undefined);
    workers[4]!.onmessage!({ data: { status: "complete", sections: [{ title: "Sheet", text: "a".repeat(XLSX_READER_MAX_SECTION_CHARS + 1) }] } });
    await assert.rejects(oversized, /invalid_response/u);
    assert.equal(workers[4]!.terminated, true);
    assert.deepEqual([...bytes], [1, 2, 3]);
  } finally {
    if (oldWorker) Object.defineProperty(globalThis, "Worker", oldWorker);
    else Reflect.deleteProperty(globalThis, "Worker");
    if (oldDocument) Object.defineProperty(globalThis, "document", oldDocument);
    else Reflect.deleteProperty(globalThis, "document");
  }
});

test("XLSX never falls back to a blocking parser when Worker is unavailable", async () => {
  await assert.rejects(parseXlsxInWorker("book.xlsx", new Uint8Array([1]), undefined, () => undefined), /xlsx_worker_unavailable/u);
});
