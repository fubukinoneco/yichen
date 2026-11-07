import type {
  StandardDocumentReaderTool,
  DocumentReaderAnchor,
  DocumentReaderOutlineEntry,
  DocumentReaderTaskSnapshot,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
import type { SourceSnapshot, SourceSpan } from "./domain/types.js";
import { validSourceReaderLocation } from "./domain/validation.js";

export const MAX_PREPARED_SOURCE_BYTES = 4 * 1024 * 1024;
const maxPreparedSourceSnapshotBytes = MAX_PREPARED_SOURCE_BYTES + 512 * 1024;
const presetQuoteCodePoints = 64;

export interface PreparedSourceReaderMetadata {
  readonly coordinateSpace: "document_reader_text_codepoints";
  readonly outline: readonly DocumentReaderOutlineEntry[];
  readonly blockLocations: readonly {
    readonly blockId: string;
    readonly anchor: DocumentReaderAnchor;
    readonly start: number;
    readonly end: number;
  }[];
}

export interface PreparedReadingSource {
  source: SourceSnapshot;
  fingerprint: string;
  format: string;
  sourceBytes: number;
  pageCount: number;
  warnings: string[];
  readonly readerMetadata?: PreparedSourceReaderMetadata;
}

export interface SourceReadingControl {
  signal: AbortSignal;
  progress(snapshot: DocumentReaderTaskSnapshot): void;
}

export async function readPreparedSource(
  reader: StandardDocumentReaderTool,
  name: string,
  bytes: Uint8Array,
  control: SourceReadingControl,
): Promise<PreparedReadingSource> {
  const formats = reader.formats().filter((entry) => entry.renderKind !== "image").map((entry) => entry.id);
  const task = reader.openTracked({ operation: "open", source_name: name, source_bytes: bytes, mime_type: null }, {
    ownerKey: "research-reader-source", signal: control.signal, allowedFormats: formats,
  });
  const unsubscribe = task.subscribe(() => control.progress(task.snapshot()));
  control.progress(task.snapshot());
  let session: Awaited<typeof task.result> | null = null;
  try {
    session = await task.result;
    const snapshot = session.snapshot();
    const anchorKind = snapshot.format === "pdf" ? "page" : "section";
    if (!Number.isSafeInteger(snapshot.pageCount) || snapshot.pageCount < 1 ||
      !validOutline(snapshot.outline, snapshot.pageCount, anchorKind)) throw new Error("reader.source.invalid_reader_output");
    const source: SourceSnapshot = {
      id: `source-${snapshot.fingerprint.slice(0, 32)}`, version: `v-${snapshot.fingerprint}`,
      title: name, mediaType: snapshot.format, parserVersion: `document-reader-v1:${snapshot.format}`,
      synthetic: false, blocks: [], spans: [],
    };
    const blockLocations: PreparedSourceReaderMetadata["blockLocations"][number][] = [];
    const warnings = snapshot.presentation?.warnings.map((warning) => warning.message) ?? [];
    let retainedBytes = 0;
    let hasText = false;
    for (let index = 0; index < snapshot.pageCount; index += 1) {
      if (control.signal.aborted) throw new Error("reader.source.cancelled");
      const page = await session.read({ version: 1, kind: anchorKind, index }, control.signal);
      if (control.signal.aborted) throw new Error("reader.source.cancelled");
      if (!validAnchor(page.anchor, snapshot.pageCount, anchorKind) || page.anchor.index !== index ||
        typeof page.text !== "string" || (page.title !== null && typeof page.title !== "string")) throw new Error("reader.source.invalid_reader_output");
      retainedBytes += new TextEncoder().encode(page.text).byteLength;
      if (retainedBytes > MAX_PREPARED_SOURCE_BYTES) throw new Error("reader.source.text_too_large");
      hasText ||= page.text.trim().length > 0;
      const paragraphs = readerParagraphs(page.text, snapshot.format === "xlsx");
      const outlineEntry = snapshot.outline.find(entry => entry.anchor.kind === page.anchor.kind && entry.anchor.index === page.anchor.index);
      const section = page.title ?? outlineEntry?.label ?? `${anchorKind === "page" ? "Page" : "Section"} ${index + 1}`;
      for (const paragraph of paragraphs) {
        if (source.blocks.length >= 10_000) throw new Error("reader.source.too_many_blocks");
        const ordinal = source.blocks.length;
        const text = paragraph.text;
        source.blocks.push({
          id: `source-block-${ordinal + 1}`, ordinal,
          kind: snapshot.format === "xlsx" ? "table" : "paragraph", text,
          section,
          page: snapshot.format === "pdf" ? page.anchor.index + 1 : null,
          quality: text.trim() ? "text" : "unreadable", required: true,
          visibility: { minReveal: 0, placeholderTitle: "来源内容", routes: [] },
          readerLocation: { version: 1, coordinateSpace: "document_reader_text_codepoints", anchor: { ...page.anchor },
            start: paragraph.start, end: paragraph.end,
            extraction: page.textExtraction ? page.textExtraction.kind === "pdf" ? {
              ...structuredClone(page.textExtraction),
              // Clipped ranges still refer to whole TextItem geometry, not glyph boxes.
              runs: page.textExtraction.runs.filter(run => run.start < paragraph.end && run.end > paragraph.start)
                .map(run => ({ ...structuredClone(run), start: Math.max(run.start, paragraph.start), end: Math.min(run.end, paragraph.end) })),
            } : structuredClone(page.textExtraction) : null },
        });
        blockLocations.push({ blockId: `source-block-${ordinal + 1}`, anchor: { ...page.anchor }, start: paragraph.start, end: paragraph.end });
        if (text.trim()) source.spans.push(presetSourceSpan(source, ordinal, text));
      }
      if (snapshot.format === "pdf" && !page.text.trim()) warnings.push(`第 ${index + 1} 页没有可提取文字；未执行 OCR。`);
    }
    if (!hasText) throw new Error(snapshot.format === "pdf" ? "reader.source.scanned_pdf_unsupported" : "reader.source.no_text");
    if (!source.blocks.every(validSourceReaderLocation)) throw new Error("reader.source.invalid_reader_output");
    const readerMetadata: PreparedSourceReaderMetadata = {
      coordinateSpace: "document_reader_text_codepoints", outline: structuredClone(snapshot.outline), blockLocations,
    };
    if (retainedSnapshotBytes(source, readerMetadata) > maxPreparedSourceSnapshotBytes) throw new Error("reader.source.text_too_large");
    return { source, fingerprint: snapshot.fingerprint, format: snapshot.format, sourceBytes: bytes.byteLength, pageCount: snapshot.pageCount, warnings, readerMetadata };
  } finally {
    unsubscribe();
    await session?.dispose();
  }
}

export function validatePreparedSource(input: unknown): PreparedReadingSource {
  if (input === null || typeof input !== "object" || Array.isArray(input)) throw new Error("reader.source.saved_invalid");
  const value = input as PreparedReadingSource;
  if (!value.source || !/^[0-9a-f]{64}$/u.test(value.fingerprint) || value.source.version !== `v-${value.fingerprint}` || value.source.synthetic !== false ||
    typeof value.source.title !== "string" || !Array.isArray(value.source.blocks) || value.source.blocks.length < 1 || value.source.blocks.length > 10_000 ||
    !Array.isArray(value.source.spans) || typeof value.format !== "string" || value.source.mediaType !== value.format ||
    value.source.id !== `source-${value.fingerprint.slice(0, 32)}` || value.source.parserVersion !== `document-reader-v1:${value.format}` ||
    !Number.isSafeInteger(value.sourceBytes) || value.sourceBytes < 1 || !Number.isSafeInteger(value.pageCount) || value.pageCount < 1 ||
    !Array.isArray(value.warnings) || value.warnings.some((warning) => typeof warning !== "string")) throw new Error("reader.source.saved_invalid");
  for (const [index, block] of value.source.blocks.entries()) {
    if (block === null || typeof block !== "object" || Array.isArray(block) ||
      block.id !== `source-block-${index + 1}` || block.ordinal !== index || !["paragraph", "table"].includes(block.kind) ||
      typeof block.text !== "string" || typeof block.section !== "string" || !["text", "unreadable"].includes(block.quality) ||
      block.required !== true || block.visibility?.minReveal !== 0 || !Array.isArray(block.visibility.routes) || block.visibility.routes.length !== 0 ||
      !validSourceReaderLocation(block) ||
      (value.format === "pdf" ? !Number.isSafeInteger(block.page) || block.page! < 1 || block.page! > value.pageCount : block.page !== null)) throw new Error("reader.source.saved_invalid");
  }
  if (value.readerMetadata === undefined) {
    if (value.source.spans.length !== 0) throw new Error("reader.source.saved_invalid");
  } else {
    validateReaderMetadata(value);
    const expectedSpans = value.source.blocks.filter(block => block.text.trim()).map(block => presetSourceSpan(value.source, block.ordinal, block.text));
    if (value.source.spans.length !== expectedSpans.length || value.source.spans.some((span, index) => !sameSpan(span, expectedSpans.at(index)!))) throw new Error("reader.source.saved_invalid");
  }
  if (retainedSnapshotBytes(value.source, value.readerMetadata) > maxPreparedSourceSnapshotBytes) throw new Error("reader.source.saved_invalid");
  return structuredClone(value);
}

function readerParagraphs(text: string, wholeSection: boolean) {
  const paragraphs: { text: string; start: number; end: number }[] = [];
  let utf16Start = 0, start = 0;
  if (!wholeSection) for (const separator of text.matchAll(/\r?\n[\t ]*\r?\n/gu)) {
    const paragraph = text.slice(utf16Start, separator.index);
    const end = start + Array.from(paragraph).length;
    paragraphs.push({ text: paragraph, start, end });
    const separatorText = separator.at(0)!;
    start = end + Array.from(separatorText).length;
    utf16Start = separator.index + separatorText.length;
  }
  const paragraph = text.slice(utf16Start);
  paragraphs.push({ text: paragraph, start, end: start + Array.from(paragraph).length });
  return paragraphs;
}

function presetSourceSpan(source: SourceSnapshot, ordinal: number, text: string): SourceSpan {
  const points = Array.from(text), end = Math.min(presetQuoteCodePoints, points.length);
  // These bounded starter quotations locate a block; they do not claim full-block coverage.
  return { id: `source-span-${ordinal + 1}`, sourceRef: source.id, sourceVersion: source.version, blockId: `source-block-${ordinal + 1}`,
    start: 0, end, exactQuote: points.slice(0, end).join(""), prefix: "", suffix: points.slice(end, end + presetQuoteCodePoints).join("") };
}

function validAnchor(input: unknown, pageCount: number, kind: "page" | "section"): input is DocumentReaderAnchor {
  if (input === null || typeof input !== "object" || Array.isArray(input)) return false;
  const anchor = input as DocumentReaderAnchor;
  return Object.keys(anchor).sort().join(",") === "index,kind,version" && anchor.version === 1 && anchor.kind === kind &&
    Number.isSafeInteger(anchor.index) && anchor.index >= 0 && anchor.index < pageCount;
}

function validOutline(input: unknown, pageCount: number, kind: "page" | "section"): input is readonly DocumentReaderOutlineEntry[] {
  return Array.isArray(input) && input.length <= 10_000 && input.every((entry: DocumentReaderOutlineEntry) =>
    entry !== null && typeof entry === "object" && !Array.isArray(entry) && Object.keys(entry).sort().join(",") === "anchor,label,level" &&
    validAnchor(entry.anchor, pageCount, kind) && typeof entry.label === "string" && Number.isSafeInteger(entry.level) && entry.level >= 1);
}

function validateReaderMetadata(value: PreparedReadingSource): void {
  const metadata = value.readerMetadata!;
  const kind = value.format === "pdf" ? "page" : "section";
  if (metadata === null || typeof metadata !== "object" || Array.isArray(metadata) ||
    Object.keys(metadata).sort().join(",") !== "blockLocations,coordinateSpace,outline" || metadata.coordinateSpace !== "document_reader_text_codepoints" ||
    !validOutline(metadata.outline, value.pageCount, kind) || !Array.isArray(metadata.blockLocations) ||
    metadata.blockLocations.length !== value.source.blocks.length) throw new Error("reader.source.saved_invalid");
  let previousIndex = -1, previousEnd = 0;
  for (const [index, blockLocator] of metadata.blockLocations.entries()) {
    const block = value.source.blocks.at(index)!;
    if (blockLocator === null || typeof blockLocator !== "object" || Array.isArray(blockLocator) ||
      Object.keys(blockLocator).sort().join(",") !== "anchor,blockId,end,start" || blockLocator.blockId !== block.id ||
      !validAnchor(blockLocator.anchor, value.pageCount, kind) || !Number.isSafeInteger(blockLocator.start) || !Number.isSafeInteger(blockLocator.end) ||
      blockLocator.start < 0 || blockLocator.end > MAX_PREPARED_SOURCE_BYTES || blockLocator.end - blockLocator.start !== Array.from(block.text).length ||
      (kind === "page" && block.page !== blockLocator.anchor.index + 1) ||
      (block.readerLocation !== undefined && (block.readerLocation.anchor.kind !== blockLocator.anchor.kind ||
        block.readerLocation.anchor.index !== blockLocator.anchor.index || block.readerLocation.start !== blockLocator.start || block.readerLocation.end !== blockLocator.end)) ||
      (blockLocator.anchor.index === previousIndex ? blockLocator.start < previousEnd + 2 : blockLocator.anchor.index !== previousIndex + 1 || blockLocator.start !== 0)) throw new Error("reader.source.saved_invalid");
    previousIndex = blockLocator.anchor.index; previousEnd = blockLocator.end;
  }
  if (previousIndex !== value.pageCount - 1) throw new Error("reader.source.saved_invalid");
}

function sameSpan(input: unknown, expected: SourceSpan): boolean {
  if (input === null || typeof input !== "object" || Array.isArray(input)) return false;
  const span = input as SourceSpan;
  return Object.keys(span).sort().join(",") === "blockId,end,exactQuote,id,prefix,sourceRef,sourceVersion,start,suffix" &&
    span.id === expected.id && span.sourceRef === expected.sourceRef && span.sourceVersion === expected.sourceVersion && span.blockId === expected.blockId &&
    span.start === expected.start && span.end === expected.end && span.exactQuote === expected.exactQuote && span.prefix === expected.prefix && span.suffix === expected.suffix;
}

function retainedSnapshotBytes(source: SourceSnapshot, metadata: PreparedSourceReaderMetadata | undefined): number {
  const encoder = new TextEncoder();
  return encoder.encode(JSON.stringify(source)).byteLength + (metadata === undefined ? 0 : encoder.encode(JSON.stringify(metadata)).byteLength);
}
