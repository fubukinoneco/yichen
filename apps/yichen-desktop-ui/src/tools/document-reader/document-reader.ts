import type {
  DocumentFidelity,
  DocumentIoWarning,
} from "../document-io/index.js";
import {
  sanitizeDocumentClassNames,
  sanitizeDocumentInlineStyle,
} from "../document-io/safe-document-style.js";
import {
  DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES,
  DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
  type DocumentReaderFormat,
  detectDocumentReaderFormat,
  documentReaderFormatDescriptor,
  selectDocumentReaderFormats,
} from "./document-reader-formats.js";
import {
  type DocumentReaderTaskHandle,
  type DocumentReaderTaskProgress,
  trackDocumentReaderTask,
} from "./document-reader-task.js";
import { createIncrementalSha256 } from "./incremental-sha256.js";
import { detectDocumentFormat } from "../document-capabilities/document-capabilities.js";
import { MAX_PDF_TEXT_GEOMETRY_RUNS, pdfTextExtraction, pdfTextGeometry, type PdfTextItemRange, type DocumentReaderTextExtraction } from "./document-reader-text-extraction.js";
export type { DocumentReaderTextExtraction } from "./document-reader-text-extraction.js";

export const DOCUMENT_READER_MAX_SOURCE_BYTES =
  DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES;
export const DOCUMENT_READER_MAX_PAGES = 5_000;
export const DOCUMENT_READER_MAX_SECTIONS = 2_000;
export const DOCUMENT_READER_MAX_SECTION_CHARS = 64_000;
export const DOCUMENT_READER_MAX_SEARCH_RESULTS = 200;
export const DOCUMENT_READER_MAX_SESSIONS = 8;
export const DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS = 4;
export const DOCUMENT_READER_MAX_CONCURRENT_RENDERS = 2;
export const DOCUMENT_READER_MAX_PENDING_RENDERS = 4;
const PDF_PAGE_TEXT_CACHE_LIMIT = 32;
const PDF_PAGE_TEXT_ITEM_LIMIT = 100_000;
const EPUB_MAX_EXTRACTED_TEXT_BYTES = 16 * 1024 * 1024;
const MARKUP_MAX_RETAINED_CHARS = 16_000_000;
const DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES = 1_048_576;

export type { DocumentReaderFormat } from "./document-reader-formats.js";

export type DocumentReaderAnchor = Readonly<{
  version: 1;
  kind: "page" | "section" | "offset";
  index: number;
}>;

export type DocumentReaderOutlineEntry = Readonly<{
  anchor: DocumentReaderAnchor;
  label: string;
  level: number;
}>;

export type DocumentReaderSearchResult = Readonly<{
  anchor: DocumentReaderAnchor;
  excerpt: string;
  matchStart: number;
  matchLength: number;
}>;

export type DocumentReaderPage = Readonly<{
  anchor: DocumentReaderAnchor;
  title: string | null;
  text: string;
  sanitizedHtml: string | null;
  imageUrl?: string | null;
  textExtraction?: DocumentReaderTextExtraction;
}>;

export type DocumentReaderSnapshot = Readonly<{
  title: string;
  fingerprint: string;
  format: DocumentReaderFormat;
  pageCount: number;
  outline: ReadonlyArray<DocumentReaderOutlineEntry>;
  presentation?: Readonly<{
    fidelity: DocumentFidelity;
    warnings: ReadonlyArray<DocumentIoWarning>;
  }>;
}>;

export type DocumentReaderOpenInput = Readonly<{
  operation: "open";
  source_bytes: Uint8Array;
  source_name: string;
  mime_type: string | null;
}>;

export type DocumentReaderOpenOptions = Readonly<{
  allowedFormats?: ReadonlyArray<DocumentReaderFormat>;
  ownerKey?: string;
  signal?: AbortSignal;
}>;

export type DocumentReaderByteSource = Readonly<{
  sizeBytes: number;
  maxRangeBytes: number;
  readRange(
    offset: number,
    length: number,
    options?: Readonly<{ signal?: AbortSignal }>,
  ): Promise<Uint8Array>;
  close(): Promise<void>;
}>;

export type DocumentReaderSourceOpenInput = Readonly<{
  operation: "open_source";
  source: DocumentReaderByteSource;
  source_name: string;
  mime_type: string | null;
}>;

export type DocumentReaderProtocolCommand =
  | DocumentReaderOpenInput
  | Readonly<{
      operation: "read";
      session_id: string;
      anchor: DocumentReaderAnchor;
    }>
  | Readonly<{
      operation: "search";
      session_id: string;
      query: string;
      limit: number;
    }>
  | Readonly<{
      operation: "close";
      session_id: string;
    }>;

export type DocumentReaderProtocolResult = Readonly<{
  status: "opened" | "read" | "searched" | "closed" | "failed";
  session_id: string | null;
  result:
    | DocumentReaderSnapshot
    | DocumentReaderPage
    | ReadonlyArray<DocumentReaderSearchResult>
    | Readonly<{ code: DocumentReaderErrorCode; message: string }>
    | null;
}>;

export type DocumentReaderProtocolAdapter = Readonly<{
  execute(
    command: DocumentReaderProtocolCommand,
    signal?: AbortSignal,
  ): Promise<DocumentReaderProtocolResult>;
  dispose(): Promise<void>;
}>;

/** Fixed main-realm operations; sessions remain in the original protocol map. */
export type DocumentReaderHostProtocolAdapter = DocumentReaderProtocolAdapter & Readonly<{
  openTracked(input: DocumentReaderOpenInput, options?: DocumentReaderOpenOptions): DocumentReaderTaskHandle<DocumentReaderProtocolResult>;
  openSourceTracked(input: DocumentReaderSourceOpenInput, options?: DocumentReaderOpenOptions): DocumentReaderTaskHandle<DocumentReaderProtocolResult>;
  renderPdfPage(sessionId: string, canvas: HTMLCanvasElement, anchor: DocumentReaderAnchor,
    scalePercent: number, signal?: AbortSignal): Promise<DocumentReaderPage>;
}>;

export type DocumentReaderSession = Readonly<{
  snapshot(): DocumentReaderSnapshot;
  read(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage>;
  renderPdfPage(
    canvas: HTMLCanvasElement,
    anchor: DocumentReaderAnchor,
    scalePercent: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage>;
  renderOfficeDocument?(
    host: HTMLElement,
    anchor: DocumentReaderAnchor,
    scalePercent: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage>;
  search(
    query: string,
    limit?: number,
    signal?: AbortSignal,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>>;
  dispose(): Promise<void>;
}>;

export type DocumentReaderErrorCode =
  | "aborted"
  | "capacity_reached"
  | "converter_required"
  | "dispose_failed"
  | "disposed"
  | "drm_unsupported"
  | "environment_unavailable"
  | "invalid_anchor"
  | "invalid_document"
  | "render_failed"
  | "source_too_large"
  | "unsupported_format";

export class DocumentReaderError extends Error {
  readonly code: DocumentReaderErrorCode;

  constructor(code: DocumentReaderErrorCode, message: string, cause?: unknown) {
    super(message, { cause });
    this.name = "DocumentReaderError";
    this.code = code;
  }
}

type StoredSection = Readonly<{
  title: string | null;
  text: string;
  html: string | null;
  imageUrl?: string | null;
  textExtraction?: DocumentReaderTextExtraction;
}>;

type PdfDocument = import("pdfjs-dist/types/src/display/api").PDFDocumentProxy;
type PdfLoadingTask =
  import("pdfjs-dist/types/src/display/api").PDFDocumentLoadingTask;
type PdfRenderTask = import("pdfjs-dist/types/src/display/api").RenderTask;
type PdfJsModule = typeof import("pdfjs-dist/legacy/build/pdf.mjs");
type PartialPdfResource = Readonly<{ destroy(): Promise<void> }>;
type ZipArchive = JSZip;
type RandomAccessZipArchive =
  import("./random-access-zip.js").RandomAccessZipArchive;
type RandomAccessZipEntry =
  import("./random-access-zip.js").RandomAccessZipEntry;
type RandomAccessZipModule = typeof import("./random-access-zip.js");
type ZipEntryStream = Readonly<{
  on(event: "data", callback: (chunk: Uint8Array) => void): ZipEntryStream;
  on(event: "error", callback: (error: Error) => void): ZipEntryStream;
  on(event: "end", callback: () => void): ZipEntryStream;
  pause(): ZipEntryStream;
  resume(): ZipEntryStream;
}>;

const SAFE_NAME = /^[^<>:"/\\|?*]{1,256}$/u;
const MARKUP_TAGS = [
  "a",
  "blockquote",
  "br",
  "code",
  "div",
  "em",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "hr",
  "img",
  "li",
  "ol",
  "p",
  "pre",
  "span",
  "strong",
  "sub",
  "sup",
  "table",
  "tbody",
  "td",
  "th",
  "thead",
  "tr",
  "ul",
] as const;
const failedPartialPdfTeardowns = new Set<PartialPdfResource>();
let pdfOpenTail: Promise<void> = Promise.resolve();
let pendingPdfOpens = 0;

export function openDocumentReader(
  input: DocumentReaderOpenInput,
  options: DocumentReaderOpenOptions = {},
): Promise<DocumentReaderSession> {
  return openDocumentReaderTracked(input, options).result;
}

export function openDocumentReaderTracked(
  input: DocumentReaderOpenInput,
  options: DocumentReaderOpenOptions = {},
): DocumentReaderTaskHandle<DocumentReaderSession> {
  let heavy = true;
  try {
    const detected = detectDocumentReaderFormat(
      input.source_name,
      input.mime_type ?? "",
      input.source_bytes,
    );
    heavy = documentReaderFormatDescriptor(detected).openCost === "heavy";
  } catch {
    // The tracked executor returns the stable unsupported-format error.
  }
  const handle = trackDocumentReaderTask(
    options.ownerKey?.trim() || "default",
    heavy,
    ({ signal, report }) =>
      openDocumentReaderDirect(
        input,
        {
          ...options,
          signal,
        },
        report,
      ),
  );
  if (options.signal !== undefined) {
    const cancel = () => handle.cancel();
    options.signal.addEventListener("abort", cancel, { once: true });
    void handle.result.then(
      () => options.signal?.removeEventListener("abort", cancel),
      () => options.signal?.removeEventListener("abort", cancel),
    );
    if (options.signal.aborted) handle.cancel();
  }
  return handle;
}

async function openDocumentReaderDirect(
  input: DocumentReaderOpenInput,
  options: DocumentReaderOpenOptions,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<DocumentReaderSession> {
  validateOpenInput(input);
  abortIfNeeded(options.signal);
  report({ phase: "detecting" });
  const sourceName = input.source_name;
  const mimeType = input.mime_type;
  const bytes = input.source_bytes.slice();
  let format: DocumentReaderFormat;
  try {
    try {
      format = detectDocumentReaderFormat(sourceName, mimeType ?? "", bytes);
    } catch (cause) {
      const verified = await detectDocumentFormat({ name: sourceName, bytes, ...(mimeType ? { mimeType } : {}), ...(options.signal ? { signal: options.signal } : {}) });
      if (!verified.verified || !selectDocumentReaderFormats().has(verified.format as DocumentReaderFormat)) throw cause;
      format = verified.format as DocumentReaderFormat;
    }
    if (["docx", "wps_ooxml"].includes(format)) {
      const verified = await detectDocumentFormat({ name: sourceName, bytes, ...(mimeType ? { mimeType } : {}), ...(options.signal ? { signal: options.signal } : {}) });
      if (!verified.verified || (verified.format !== "docx" && verified.format !== "wps_ooxml")) {
        throw new DocumentReaderError("invalid_document", "The Office container does not contain the selected word-processing format.");
      }
      format = verified.format;
    }
  } catch (cause) {
    throw new DocumentReaderError(
      "unsupported_format",
      "The selected document format is not supported by the reader.",
      cause,
    );
  }
  const descriptor = documentReaderFormatDescriptor(format);
  if (bytes.byteLength > descriptor.maxSourceBytes) {
    throw new DocumentReaderError(
      "source_too_large",
      `The selected ${format} document exceeds its reader limit.`,
    );
  }
  const allowedFormats = selectDocumentReaderFormats(options.allowedFormats);
  if (!allowedFormats.has(format)) {
    throw new DocumentReaderError(
      "unsupported_format",
      "This reader consumer has not enabled the selected document format.",
    );
  }
  abortIfNeeded(options.signal);
  report({ phase: "hashing" });
  const fingerprint = await documentFingerprint(bytes);
  abortIfNeeded(options.signal);
  report({
    phase: descriptor.sourceKind === "archive" ? "decompressing" : "parsing",
  });
  if (format === "pdf") {
    return openPdf(sourceName, bytes, fingerprint, options.signal);
  }
  if (format === "epub") return openEpub(sourceName, bytes, fingerprint);
  if (format === "xlsx") {
    try {
      const { parseXlsxInWorker } = await import("./xlsx-reader-client.js");
      const parsed = await parseXlsxInWorker(sourceName, bytes, options.signal, report);
      abortIfNeeded(options.signal);
      const sections = parsed.map((section) => ({ ...section, html: null }));
      report({ phase: "indexing" });
      return new SectionDocumentReader(sourceName, fingerprint, "xlsx", sections, () => undefined, {
        fidelity: "plain_text_recovery",
        warnings: [{ code: "unsupported_feature", message: "Read-only spreadsheet text with sheet names and cell coordinates. Formulas use cached values; layout, charts, macros and external links are not executed or round-tripped." }],
      });
    } catch (cause) {
      if (options.signal?.aborted) abortIfNeeded(options.signal);
      throw new DocumentReaderError(
        cause instanceof Error && cause.message === "document_reader.xlsx_worker_unavailable" ? "environment_unavailable" : "invalid_document",
        "The spreadsheet could not be read by the isolated XLSX worker.",
        cause,
      );
    }
  }
  if (
    format === "docx" ||
    format === "wps_ooxml" ||
    format === "legacy_doc" ||
    format === "legacy_wps"
  ) {
    return openOfficeDocument(
      format,
      sourceName,
      bytes,
      fingerprint,
      options.signal,
    );
  }
  if (format === "image") {
    return openImageDocument(sourceName, bytes, fingerprint);
  }
  if (format === "image_archive") {
    return openImageArchive(
      sourceName,
      bytes,
      fingerprint,
      options.signal,
      report,
    );
  }
  if (format === "mobi") {
    return openMobiDocument(
      sourceName,
      bytes,
      fingerprint,
      options.signal,
      report,
    );
  }
  const sections = await parseTextDocument(format, sourceName, bytes);
  report({ phase: "indexing" });
  return new SectionDocumentReader(
    sourceName,
    fingerprint,
    format,
    sections,
    () => undefined,
    format === "html"
      ? {
          fidelity: "sanitized_structure",
          warnings: [
            {
              code: "unsupported_feature",
              message:
                "Scripts, embedded frames, active media, and unscoped style sheets are not loaded.",
            },
          ],
        }
      : undefined,
  );
}

export function openDocumentReaderSource(
  input: DocumentReaderSourceOpenInput,
  options: DocumentReaderOpenOptions = {},
): Promise<DocumentReaderSession> {
  return openDocumentReaderSourceTracked(input, options).result;
}

export function openDocumentReaderSourceTracked(
  input: DocumentReaderSourceOpenInput,
  options: DocumentReaderOpenOptions = {},
): DocumentReaderTaskHandle<DocumentReaderSession> {
  validateSourceOpenInput(input);
  const handle = trackDocumentReaderTask(
    options.ownerKey?.trim() || "default",
    true,
    ({ signal, report }) =>
      openDocumentReaderSourceDirect(
        input,
        signal,
        options.allowedFormats,
        report,
      ),
  );
  if (options.signal !== undefined) {
    const cancel = () => handle.cancel();
    options.signal.addEventListener("abort", cancel, { once: true });
    void handle.result.then(
      () => options.signal?.removeEventListener("abort", cancel),
      () => options.signal?.removeEventListener("abort", cancel),
    );
    if (options.signal.aborted) handle.cancel();
  }
  return handle;
}

async function openDocumentReaderSourceDirect(
  input: DocumentReaderSourceOpenInput,
  signal: AbortSignal,
  allowedFormatIds: ReadonlyArray<DocumentReaderFormat> | undefined,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<DocumentReaderSession> {
  let sourceOwned = true;
  try {
    abortIfNeeded(signal);
    report({ phase: "detecting" });
    const headerLength = Math.min(
      input.source.maxRangeBytes,
      DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES,
      input.source.sizeBytes,
      65_536,
    );
    const header = await input.source.readRange(0, headerLength, { signal });
    if (!(header instanceof Uint8Array) || header.byteLength !== headerLength) {
      throw new DocumentReaderError(
        "invalid_document",
        "The ranged document source returned an incomplete header.",
      );
    }
    const format = detectDocumentReaderFormat(
      input.source_name,
      input.mime_type ?? "",
      header,
    );
    const descriptor = documentReaderFormatDescriptor(format);
    if (input.source.sizeBytes > descriptor.maxSourceBytes) {
      throw new DocumentReaderError(
        "source_too_large",
        `The selected ${format} document exceeds its reader limit.`,
      );
    }
    if (!selectDocumentReaderFormats(allowedFormatIds).has(format)) {
      throw new DocumentReaderError(
        "unsupported_format",
        "This reader consumer has not enabled the selected document format.",
      );
    }
    report({
      phase: "hashing",
      completedUnits: 0,
      totalUnits: input.source.sizeBytes,
    });
    const fingerprint = await documentSourceFingerprint(
      input.source,
      signal,
      report,
    );
    abortIfNeeded(signal);
    if (format === "epub" || format === "image_archive") {
      report({ phase: "decompressing" });
      sourceOwned = false;
      return await openRandomAccessArchiveSource(
        format,
        input.source_name,
        input.source,
        fingerprint,
        signal,
        report,
      );
    }
    if (format !== "pdf") {
      throw new DocumentReaderError(
        "converter_required",
        "Large archive sources require the random-access archive provider.",
      );
    }
    report({ phase: "parsing" });
    sourceOwned = false;
    const session = await openPdfSource(
      input.source_name,
      input.source,
      fingerprint,
      signal,
    );
    return session;
  } catch (cause) {
    if (sourceOwned) {
      let cleanupCause: unknown;
      try {
        await input.source.close();
      } catch (error) {
        cleanupCause = error;
      }
      if (cleanupCause !== undefined) {
        throw readerCleanupFailure(
          cause,
          [cleanupCause],
          "The failed ranged document open could not release its source.",
          "document_reader.ranged_source_disposal_failed",
        );
      }
    }
    throw cause;
  }
}

async function openRandomAccessArchiveSource(
  format: "epub" | "image_archive",
  name: string,
  source: DocumentReaderByteSource,
  fingerprint: string,
  signal: AbortSignal,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<DocumentReaderSession> {
  let archive: RandomAccessZipArchive | null = null;
  let resourcesReleased = false;
  let zipModule: RandomAccessZipModule | null = null;
  try {
    abortIfNeeded(signal);
    zipModule = await import("./random-access-zip.js");
    abortIfNeeded(signal);
    const archiveSource = Object.freeze({
      sizeBytes: source.sizeBytes,
      maxRangeBytes: Math.min(
        source.maxRangeBytes,
        DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES,
      ),
      readRange: (
        offset: number,
        length: number,
        options: Readonly<{ signal?: AbortSignal }> = {},
      ) => source.readRange(offset, length, options),
    });
    archive = await zipModule.openRandomAccessZip(archiveSource, {
      maxEntries:
        format === "epub" ? 4_000 : Math.min(DOCUMENT_READER_MAX_PAGES, 4_096),
      maxEntryBytes: IMAGE_ARCHIVE_MAX_ENTRY_BYTES,
      maxTotalBytes: DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES,
      signal,
    });
    abortIfNeeded(signal);
    if (format === "epub") {
      const sections = await parseEpubArchive(
        createRandomAccessEpubArchive(archive),
        signal,
      );
      report({ phase: "indexing" });
      const cleanupFailures = await closeRandomAccessResources(archive, source);
      resourcesReleased = true;
      archive = null;
      if (cleanupFailures.length > 0) {
        throw readerCleanupFailure(
          null,
          cleanupFailures,
          "The parsed EPUB could not release its archive source.",
          "document_reader.epub_disposal_failed",
        );
      }
      return new SectionDocumentReader(name, fingerprint, "epub", sections);
    }
    const pages = validateRandomAccessImagePages(archive.entries);
    const ownedArchive = archive;
    const session = new RandomAccessImageArchiveReader(
      name,
      fingerprint,
      pages,
      ownedArchive,
      source,
    );
    archive = null;
    return session;
  } catch (cause) {
    if (!resourcesReleased) {
      const cleanupFailures = await closeRandomAccessResources(archive, source);
      resourcesReleased = true;
      archive = null;
      if (cleanupFailures.length > 0) {
        throw readerCleanupFailure(
          cause,
          cleanupFailures,
          "The failed archive open could not release all resources.",
          "document_reader.archive_open_disposal_failed",
        );
      }
    }
    throw normalizeRandomAccessArchiveCause(cause, zipModule);
  }
}

async function closeRandomAccessResources(
  archive: RandomAccessZipArchive | null,
  source: DocumentReaderByteSource,
): Promise<unknown[]> {
  const failures: unknown[] = [];
  if (archive !== null) {
    try {
      await archive.close();
    } catch (cause) {
      failures.push(cause);
    }
  }
  try {
    await source.close();
  } catch (cause) {
    failures.push(cause);
  }
  return failures;
}

function readerCleanupFailure(
  rootCause: unknown | null,
  cleanupFailures: ReadonlyArray<unknown>,
  message: string,
  aggregateMessage: string,
): DocumentReaderError {
  return new DocumentReaderError(
    "dispose_failed",
    message,
    new AggregateError(
      rootCause === null
        ? [...cleanupFailures]
        : [rootCause, ...cleanupFailures],
      aggregateMessage,
    ),
  );
}

function normalizeRandomAccessArchiveCause(
  cause: unknown,
  zipModule: RandomAccessZipModule | null,
): DocumentReaderError {
  if (cause instanceof DocumentReaderError) return cause;
  if (cause instanceof DOMException && cause.name === "AbortError") {
    return new DocumentReaderError(
      "aborted",
      "The archive reader operation was cancelled.",
      cause,
    );
  }
  const zipError =
    zipModule !== null && cause instanceof zipModule.RandomAccessZipError
      ? cause
      : cause instanceof Error &&
          cause.name === "RandomAccessZipError" &&
          "code" in cause &&
          typeof cause.code === "string"
        ? cause
        : null;
  if (zipError !== null) {
    if (zipError.code === "source_too_large") {
      return new DocumentReaderError(
        "source_too_large",
        "The archive exceeds the ranged reader limit.",
        cause,
      );
    }
    if (zipError.code === "capacity_reached") {
      return new DocumentReaderError(
        "capacity_reached",
        "The archive reader has reached its operation limit.",
        cause,
      );
    }
    if (zipError.code === "encrypted_archive") {
      return new DocumentReaderError(
        "drm_unsupported",
        "Encrypted archives are not supported.",
        cause,
      );
    }
    if (zipError.code === "cleanup_failed") {
      return new DocumentReaderError(
        "dispose_failed",
        "The archive reader could not release its resources.",
        cause,
      );
    }
  }
  return new DocumentReaderError(
    "invalid_document",
    "The ranged archive could not be opened.",
    cause,
  );
}

async function documentSourceFingerprint(
  source: DocumentReaderByteSource,
  signal: AbortSignal,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<string> {
  const digest = createIncrementalSha256();
  const rangeBytes = Math.min(
    source.maxRangeBytes,
    DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES,
  );
  let offset = 0;
  while (offset < source.sizeBytes) {
    abortIfNeeded(signal);
    const requestedBytes = Math.min(rangeBytes, source.sizeBytes - offset);
    const chunk = await source.readRange(offset, requestedBytes, { signal });
    if (!(chunk instanceof Uint8Array) || chunk.byteLength !== requestedBytes) {
      throw new DocumentReaderError(
        "invalid_document",
        "The ranged document source returned an incomplete fingerprint chunk.",
      );
    }
    digest.update(chunk);
    offset += chunk.byteLength;
    report({
      phase: "hashing",
      completedUnits: offset,
      totalUnits: source.sizeBytes,
    });
    if (offset % (8 * rangeBytes) === 0) await yieldToEventLoop();
  }
  return digest.digestHex();
}

function validateSourceOpenInput(input: DocumentReaderSourceOpenInput): void {
  if (
    input === null ||
    typeof input !== "object" ||
    input.operation !== "open_source" ||
    !safeDisplayName(input.source_name) ||
    input.source === null ||
    typeof input.source !== "object" ||
    !Number.isSafeInteger(input.source.sizeBytes) ||
    input.source.sizeBytes < 1 ||
    input.source.sizeBytes > DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES ||
    !Number.isSafeInteger(input.source.maxRangeBytes) ||
    input.source.maxRangeBytes < 1 ||
    typeof input.source.readRange !== "function" ||
    typeof input.source.close !== "function"
  ) {
    throw new DocumentReaderError(
      "invalid_document",
      "The ranged document source is invalid or exceeds the reader limit.",
    );
  }
}

export function createDocumentReaderProtocolAdapter(): DocumentReaderProtocolAdapter {
  return createDocumentReaderProtocolAdapterForTesting(openDocumentReader);
}

export function createDocumentReaderHostProtocolAdapter(ports: Readonly<{
  openTracked: typeof openDocumentReaderTracked;
  openSourceTracked: typeof openDocumentReaderSourceTracked;
}>): DocumentReaderHostProtocolAdapter {
  return createDocumentReaderProtocolAdapterCore(input => ports.openTracked(input).result, ports);
}

/** @internal Test seam for exercising adapter ownership failure paths. */
export function createDocumentReaderProtocolAdapterForTesting(
  openSession: (
    input: DocumentReaderOpenInput,
  ) => Promise<DocumentReaderSession>,
): DocumentReaderProtocolAdapter {
  return createDocumentReaderProtocolAdapterCore(openSession);
}

function createDocumentReaderProtocolAdapterCore(
  openSession: (input: DocumentReaderOpenInput) => Promise<DocumentReaderSession>,
  tracked?: Readonly<{
    openTracked: typeof openDocumentReaderTracked;
    openSourceTracked: typeof openDocumentReaderSourceTracked;
  }>,
): DocumentReaderHostProtocolAdapter {
  const sessions = new Map<string, DocumentReaderSession>();
  const reservedSessionIds = new Set<string>();
  const openOperations = new Set<Promise<DocumentReaderProtocolResult>>();
  const closeOperations = new Set<Promise<void>>();
  const failedSessions = new Set<DocumentReaderSession>();
  const teardownFailures = new Map<
    DocumentReaderSession,
    DocumentReaderError
  >();
  let disposed = false;
  let disposePromise: Promise<void> | null = null;
  const trackedOpens = new Set<DocumentReaderTaskHandle<DocumentReaderSession>>();
  const reserveOpen = () => {
    if (disposed) throw new DocumentReaderError("disposed", "The document-reader protocol adapter is closed.");
    if (sessions.size + openOperations.size + closeOperations.size + failedSessions.size >= DOCUMENT_READER_MAX_SESSIONS)
      throw new DocumentReaderError("environment_unavailable", "The document-reader session limit has been reached.");
    const id = createReaderSessionId(sessions, reservedSessionIds);
    reservedSessionIds.add(id);
    return id;
  };
  const adoptOpen = (id: string, start: () => Promise<DocumentReaderSession>) => {
    const opening = (async (): Promise<DocumentReaderProtocolResult> => {
      let uncommittedSession: DocumentReaderSession | null = null;
      try {
        uncommittedSession = await start();
        if (disposed) throw new DocumentReaderError("disposed", "The document-reader protocol adapter is closed.");
        const snapshot = uncommittedSession.snapshot();
        sessions.set(id, uncommittedSession);
        uncommittedSession = null;
        return { status: "opened", session_id: id, result: snapshot };
      } finally {
        reservedSessionIds.delete(id);
        if (uncommittedSession !== null) await disposeReaderSession(uncommittedSession);
      }
    })();
    openOperations.add(opening);
    void opening.then(() => openOperations.delete(opening), () => openOperations.delete(opening));
    return opening;
  };
  const openTracked = (
    input: DocumentReaderOpenInput | DocumentReaderSourceOpenInput,
    options: DocumentReaderOpenOptions = {},
  ): DocumentReaderTaskHandle<DocumentReaderProtocolResult> => {
    if (tracked === undefined) throw new DocumentReaderError("environment_unavailable", "Tracked host opens are unavailable.");
    const id = reserveOpen();
    let handle: DocumentReaderTaskHandle<DocumentReaderSession>;
    try {
      handle = input.operation === "open" ? tracked.openTracked(input, options) : tracked.openSourceTracked(input, options);
    } catch (cause) { reservedSessionIds.delete(id); throw cause; }
    trackedOpens.add(handle);
    const result = adoptOpen(id, () => handle.result);
    void result.then(() => trackedOpens.delete(handle), () => trackedOpens.delete(handle));
    return Object.freeze({ snapshot: handle.snapshot, subscribe: handle.subscribe, cancel: handle.cancel, result });
  };
  const execute = async (
    command: DocumentReaderProtocolCommand,
    signal?: AbortSignal,
  ): Promise<DocumentReaderProtocolResult> => {
    let sessionId: string | null = null;
    try {
      if (command === null || typeof command !== "object") {
        throw new DocumentReaderError(
          "invalid_document",
          "The document-reader command is invalid.",
        );
      }
      if (
        "session_id" in command &&
        typeof command.session_id === "string" &&
        isReaderSessionId(command.session_id)
      ) {
        sessionId = command.session_id;
      }
      if (disposed) {
        throw new DocumentReaderError(
          "disposed",
          "The document-reader protocol adapter is closed.",
        );
      }
      switch (command.operation) {
        case "open": {
          const result = await adoptOpen(reserveOpen(), () => openSession(command));
          sessionId = result.session_id;
          return result;
        }
        case "read": {
          const session = requireReaderSession(sessions, command.session_id);
          return {
            status: "read",
            session_id: command.session_id,
            result: await session.read(command.anchor, signal),
          };
        }
        case "search": {
          const session = requireReaderSession(sessions, command.session_id);
          return {
            status: "searched",
            session_id: command.session_id,
            result: await session.search(command.query, command.limit, signal),
          };
        }
        case "close": {
          const session = requireReaderSession(sessions, command.session_id);
          sessions.delete(command.session_id);
          const closing = disposeReaderSession(session);
          closeOperations.add(closing);
          try {
            await closing;
          } finally {
            closeOperations.delete(closing);
          }
          return {
            status: "closed",
            session_id: command.session_id,
            result: null,
          };
        }
      }
      throw new DocumentReaderError(
        "invalid_document",
        "The document-reader operation is invalid.",
      );
    } catch (cause) {
      const error =
        cause instanceof DocumentReaderError
          ? cause
          : new DocumentReaderError(
              "invalid_document",
              "The document-reader command failed.",
              cause,
            );
      return {
        status: "failed",
        session_id: sessionId,
        result: { code: error.code, message: error.message.slice(0, 512) },
      };
    }
  };
  return Object.freeze({
    execute,
    openTracked: (input: DocumentReaderOpenInput, options?: DocumentReaderOpenOptions) => openTracked(input, options),
    openSourceTracked: (input: DocumentReaderSourceOpenInput, options?: DocumentReaderOpenOptions) => openTracked(input, options),
    renderPdfPage: (sessionId: string, canvas: HTMLCanvasElement, anchor: DocumentReaderAnchor,
      scalePercent: number, signal?: AbortSignal) => {
      if (disposed) return Promise.reject(new DocumentReaderError("disposed", "The document-reader protocol adapter is closed."));
      return requireReaderSession(sessions, sessionId).renderPdfPage(canvas, anchor, scalePercent, signal);
    },
    dispose: () => {
      if (disposePromise !== null) return disposePromise;
      disposed = true;
      for (const handle of trackedOpens) handle.cancel();
      const active = [...new Set([...sessions.values(), ...failedSessions])];
      const opening = [...openOperations];
      const closing = [...closeOperations];
      sessions.clear();
      disposePromise = Promise.allSettled([
        ...active.map((session) => disposeReaderSession(session)),
        ...opening,
        ...closing,
      ]).then(() => {
        const failure = teardownFailures.values().next().value;
        if (failure !== undefined) throw failure;
      });
      return disposePromise;
    },
  });

  async function disposeReaderSession(
    session: DocumentReaderSession,
  ): Promise<void> {
    try {
      await session.dispose();
      failedSessions.delete(session);
      teardownFailures.delete(session);
    } catch (cause) {
      const error =
        cause instanceof DocumentReaderError && cause.code === "dispose_failed"
          ? cause
          : new DocumentReaderError(
              "dispose_failed",
              "The document-reader session could not be fully released.",
              cause,
            );
      failedSessions.add(session);
      teardownFailures.set(session, error);
      throw error;
    }
  }
}

function requireReaderSession(
  sessions: ReadonlyMap<string, DocumentReaderSession>,
  sessionId: string,
): DocumentReaderSession {
  if (!isReaderSessionId(sessionId)) {
    throw new DocumentReaderError(
      "invalid_document",
      "The document-reader session identifier is invalid.",
    );
  }
  const session = sessions.get(sessionId);
  if (session === undefined) {
    throw new DocumentReaderError(
      "disposed",
      "The document-reader session is unavailable.",
    );
  }
  return session;
}

function isReaderSessionId(value: string): boolean {
  return /^[!-~]{1,128}$/u.test(value);
}

function createReaderSessionId(
  sessions: ReadonlyMap<string, DocumentReaderSession>,
  reserved: ReadonlySet<string>,
): string {
  for (let attempt = 0; attempt < 4; attempt += 1) {
    const bytes = globalThis.crypto?.getRandomValues(new Uint8Array(16));
    if (bytes === undefined) break;
    const candidate = `reader-${Array.from(bytes, (value) =>
      value.toString(16).padStart(2, "0"),
    ).join("")}`;
    if (!sessions.has(candidate) && !reserved.has(candidate)) return candidate;
  }
  throw new DocumentReaderError(
    "environment_unavailable",
    "A unique document-reader session identifier is unavailable.",
  );
}

function validateScalePercent(scalePercent: number): void {
  if (
    !Number.isSafeInteger(scalePercent) ||
    scalePercent < 50 ||
    scalePercent > 300
  ) {
    throw new DocumentReaderError(
      "invalid_anchor",
      "PDF zoom must be between 50% and 300%.",
    );
  }
}

async function documentFingerprint(bytes: Uint8Array): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    throw new DocumentReaderError(
      "environment_unavailable",
      "Document identity hashing is unavailable.",
    );
  }
  const digest = await subtle.digest("SHA-256", bytes.slice().buffer);
  return [...new Uint8Array(digest)]
    .map((value) => value.toString(16).padStart(2, "0"))
    .join("");
}

function validateOpenInput(input: DocumentReaderOpenInput): void {
  if (
    input === null ||
    typeof input !== "object" ||
    input.operation !== "open" ||
    !(input.source_bytes instanceof Uint8Array) ||
    input.source_bytes.byteLength === 0 ||
    input.source_bytes.byteLength > DOCUMENT_READER_MAX_SOURCE_BYTES ||
    typeof input.source_name !== "string" ||
    !safeDisplayName(input.source_name) ||
    !(
      input.mime_type === null ||
      (typeof input.mime_type === "string" &&
        Array.from(input.mime_type).length <= 128)
    )
  ) {
    throw new DocumentReaderError(
      input?.source_bytes instanceof Uint8Array &&
        input.source_bytes.byteLength > DOCUMENT_READER_MAX_SOURCE_BYTES
        ? "source_too_large"
        : "invalid_document",
      "The selected document is empty, too large, or has an invalid name.",
    );
  }
}

function safeDisplayName(value: string): boolean {
  return SAFE_NAME.test(value) && hasNoControlCharacters(value);
}

function hasNoControlCharacters(value: string): boolean {
  return [...value].every((character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint >= 32 && (codePoint < 127 || codePoint > 159);
  });
}

async function parseTextDocument(
  format: Extract<
    DocumentReaderFormat,
    "plain_text" | "markdown" | "html" | "fb2"
  >,
  name: string,
  bytes: Uint8Array,
): Promise<ReadonlyArray<StoredSection>> {
  const text = decodeText(bytes);
  if (format === "plain_text") return paginatePlainText(text);
  if (format === "markdown") {
    const { marked } = await import("marked");
    const sections: StoredSection[] = [];
    const retainedBudget = { remainingChars: MARKUP_MAX_RETAINED_CHARS };
    for (const chunk of splitMarkupSource(text)) {
      const rendered = await marked.parse(chunk, {
        async: false,
        gfm: true,
      });
      appendRetainedSection(
        sections,
        sectionFromMarkup(null, await sanitizeMarkup(String(rendered))),
        retainedBudget,
      );
    }
    return sections;
  }
  if (format === "html") {
    return sanitizeMarkupSections(null, text, false, {
      remainingChars: MARKUP_MAX_RETAINED_CHARS,
    });
  }
  return parseFb2(name, text);
}

function decodeText(bytes: Uint8Array): string {
  if (bytes.byteLength >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
    return new TextDecoder("utf-16le", { fatal: false }).decode(
      bytes.subarray(2),
    );
  }
  if (bytes.byteLength >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
    const swapped = bytes.slice(2);
    for (let index = 0; index + 1 < swapped.length; index += 2) {
      const first = swapped[index] ?? 0;
      swapped[index] = swapped[index + 1] ?? 0;
      swapped[index + 1] = first;
    }
    return new TextDecoder("utf-16le", { fatal: false }).decode(swapped);
  }
  const source = startsWith(bytes, [0xef, 0xbb, 0xbf])
    ? bytes.subarray(3)
    : bytes;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(source);
  } catch {
    try {
      return new TextDecoder("gb18030", { fatal: true }).decode(source);
    } catch {
      return new TextDecoder("utf-8", { fatal: false }).decode(source);
    }
  }
}

function paginatePlainText(text: string): ReadonlyArray<StoredSection> {
  const normalized = text.replaceAll("\0", "").replaceAll("\r\n", "\n");
  if (normalized.length === 0) return [{ title: null, text: "", html: "" }];
  const sections: StoredSection[] = [];
  let offset = 0;
  while (offset < normalized.length) {
    const end = safeUtf16End(
      normalized,
      offset,
      offset + DOCUMENT_READER_MAX_SECTION_CHARS,
    );
    const page = normalized.slice(offset, end);
    sections.push({ title: null, text: page, html: null });
    offset = end;
    if (sections.length >= DOCUMENT_READER_MAX_SECTIONS) break;
  }
  return sections;
}

async function parseFb2(
  name: string,
  text: string,
): Promise<ReadonlyArray<StoredSection>> {
  if (/<!DOCTYPE|<!ENTITY/iu.test(text)) {
    throw new DocumentReaderError(
      "invalid_document",
      "External XML declarations are not supported in FB2 documents.",
    );
  }
  if (typeof DOMParser === "undefined") {
    throw new DocumentReaderError(
      "environment_unavailable",
      "FB2 parsing requires the browser document parser.",
    );
  }
  const document = new DOMParser().parseFromString(text, "application/xml");
  if (document.querySelector("parsererror") !== null) {
    throw new DocumentReaderError(
      "invalid_document",
      "The FB2 document is malformed.",
    );
  }
  let nodes = [...document.querySelectorAll("body > section")];
  if (nodes.length === 0) {
    nodes = [...document.querySelectorAll("body section")];
  }
  if (nodes.length > DOCUMENT_READER_MAX_SECTIONS) {
    throw new DocumentReaderError(
      "invalid_document",
      "The FB2 section count exceeds the reader limit.",
    );
  }
  if (nodes.length === 0) {
    const body = document.querySelector("body");
    if (body === null) {
      throw new DocumentReaderError(
        "invalid_document",
        `${name} has no readable FB2 body.`,
      );
    }
    nodes.push(body);
  }
  const sections: StoredSection[] = [];
  const retainedBudget = { remainingChars: MARKUP_MAX_RETAINED_CHARS };
  for (const node of nodes) {
    const title = normalizeDocumentReaderLabel(
      node.querySelector("title")?.textContent ?? "",
    );
    const nextSections = await sanitizeMarkupSections(
      title,
      node.innerHTML,
      false,
      retainedBudget,
    );
    if (sections.length + nextSections.length > DOCUMENT_READER_MAX_SECTIONS) {
      throw new DocumentReaderError(
        "invalid_document",
        "The FB2 content exceeds the reader pagination limit.",
      );
    }
    sections.push(...nextSections);
  }
  return sections;
}

async function sanitizeMarkupSections(
  title: string | null,
  markup: string,
  inferTitle: boolean,
  retainedBudget: { remainingChars: number },
): Promise<ReadonlyArray<StoredSection>> {
  const sections: StoredSection[] = [];
  for (const [index, chunk] of splitMarkupSource(markup).entries()) {
    const html = await sanitizeMarkup(chunk);
    const sectionTitle =
      index === 0
        ? (title ?? (inferTitle ? titleFromSanitizedMarkup(html) : null))
        : null;
    appendRetainedSection(
      sections,
      sectionFromMarkup(sectionTitle, html),
      retainedBudget,
    );
  }
  return sections;
}

function appendRetainedSection(
  sections: StoredSection[],
  section: StoredSection,
  budget: { remainingChars: number },
): void {
  const retainedChars = section.text.length + (section.html?.length ?? 0);
  if (retainedChars > budget.remainingChars) {
    throw new DocumentReaderError(
      "invalid_document",
      "The document retained content exceeds the reader memory budget.",
    );
  }
  budget.remainingChars -= retainedChars;
  sections.push(section);
}

function splitMarkupSource(value: string): ReadonlyArray<string> {
  if (value.length === 0) return [""];
  const chunks: string[] = [];
  let offset = 0;
  while (offset < value.length) {
    const preferredEnd = safeUtf16End(
      value,
      offset,
      offset + DOCUMENT_READER_MAX_SECTION_CHARS,
    );
    let end = preferredEnd;
    if (preferredEnd < value.length) {
      const newlineEnd = value.lastIndexOf("\n", preferredEnd) + 1;
      const tagEnd = value.lastIndexOf(">", preferredEnd) + 1;
      const boundary = Math.max(newlineEnd, tagEnd);
      if (boundary > offset + DOCUMENT_READER_MAX_SECTION_CHARS / 2) {
        end = boundary;
      }
    }
    chunks.push(value.slice(offset, end));
    offset = end;
    if (chunks.length > DOCUMENT_READER_MAX_SECTIONS) {
      throw new DocumentReaderError(
        "invalid_document",
        "The document exceeds the reader pagination limit.",
      );
    }
  }
  return chunks;
}

async function sanitizeMarkup(markup: string): Promise<string> {
  if (markup.length > DOCUMENT_READER_MAX_SECTION_CHARS * 8) {
    throw new DocumentReaderError(
      "invalid_document",
      "A rendered document section exceeds the reader limit.",
    );
  }
  const boundedMarkup = markup;
  if (typeof window === "undefined")
    return escapeHtml(stripMarkup(boundedMarkup));
  const { default: createDOMPurify } = await import("dompurify");
  const purifier = createDOMPurify(window);
  purifier.addHook("uponSanitizeAttribute", (element, hookEvent) => {
    if (hookEvent.attrName === "class") {
      const safeClasses = sanitizeDocumentClassNames(hookEvent.attrValue);
      if (safeClasses === null) hookEvent.keepAttr = false;
      else hookEvent.attrValue = safeClasses;
      return;
    }
    if (hookEvent.attrName !== "style") return;
    const safeStyle = sanitizeDocumentInlineStyle(
      element.ownerDocument,
      hookEvent.attrValue,
    );
    if (safeStyle === null) {
      hookEvent.keepAttr = false;
    } else {
      hookEvent.attrValue = safeStyle;
    }
  });
  return purifier.sanitize(boundedMarkup, {
    ALLOWED_TAGS: [...MARKUP_TAGS],
    ALLOWED_ATTR: [
      "alt",
      "class",
      "colspan",
      "height",
      "rowspan",
      "src",
      "style",
      "width",
    ],
    ADD_DATA_URI_TAGS: ["img"],
    ALLOWED_URI_REGEXP:
      /^data:image\/(?:apng|avif|bmp|gif|jpeg|png|webp)(?:;[^,]*)?;base64,[a-z0-9+/=\s]+$/iu,
    ALLOW_DATA_ATTR: false,
    ALLOW_ARIA_ATTR: false,
    FORBID_TAGS: [
      "audio",
      "embed",
      "form",
      "iframe",
      "object",
      "script",
      "style",
      "svg",
      "video",
    ],
    KEEP_CONTENT: true,
    RETURN_TRUSTED_TYPE: false,
  }) as string;
}

function sectionFromMarkup(title: string | null, html: string): StoredSection {
  const extracted = stripMarkup(html);
  const text = extracted.slice(
    0,
    safeUtf16End(extracted, 0, DOCUMENT_READER_MAX_SECTION_CHARS),
  );
  return { title, text, html };
}

function stripMarkup(value: string): string {
  if (typeof DOMParser !== "undefined") {
    const parsed = new DOMParser().parseFromString(value, "text/html");
    for (const element of parsed.body.querySelectorAll(
      "address, blockquote, br, div, dl, fieldset, figure, footer, form, h1, h2, h3, h4, h5, h6, header, hr, li, main, nav, ol, p, pre, section, table, td, th, tr, ul",
    )) {
      element.append(parsed.createTextNode(" "));
    }
    return (parsed.body.textContent ?? "").replace(/\s+/gu, " ").trim();
  }
  return value
    .replace(/<[^>]*>/gu, " ")
    .replace(/&nbsp;/giu, " ")
    .replace(/&lt;/giu, "<")
    .replace(/&gt;/giu, ">")
    .replace(/&amp;/giu, "&")
    .replace(/\s+/gu, " ")
    .trim();
}

function titleFromSanitizedMarkup(value: string): string | null {
  if (typeof DOMParser === "undefined") return null;
  const parsed = new DOMParser().parseFromString(value, "text/html");
  return normalizeDocumentReaderLabel(
    parsed.body.querySelector("h1, h2")?.textContent ?? "",
  );
}

const IMAGE_ARCHIVE_MAX_ENTRY_BYTES = 128 * 1024 * 1024;
const IMAGE_ARCHIVE_LAZY_CACHE_MAX_PAGES = 8;
const IMAGE_ARCHIVE_LAZY_CACHE_MAX_BYTES = 128 * 1024 * 1024;
const imageNameCollator = new Intl.Collator(undefined, {
  numeric: true,
  sensitivity: "base",
});

async function openOfficeDocument(
  format: Extract<
    DocumentReaderFormat,
    "docx" | "wps_ooxml" | "legacy_doc" | "legacy_wps"
  >,
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  signal?: AbortSignal,
): Promise<DocumentReaderSession> {
  abortIfNeeded(signal);
  try {
    const { importDocumentBytes } = await import("../document-io/document-io.js");
    const document = await importDocumentBytes(
      {
        name,
        bytes,
        ...(format === "docx" ? { mimeType: "application/msword" } : {}),
      },
      {
        maxInputBytes: DOCUMENT_READER_MAX_SOURCE_BYTES,
        ...(signal === undefined ? {} : { signal }),
      },
    );
    abortIfNeeded(signal);
    const sections = await sanitizeMarkupSections(null, document.html, true, {
      remainingChars: MARKUP_MAX_RETAINED_CHARS,
    });
    if (sections.length === 0) {
      throw new DocumentReaderError(
        "invalid_document",
        "The office document has no readable content.",
      );
    }
    const presentation = {
      fidelity: document.fidelity,
      warnings: document.warnings,
    } as const;
    return format === "docx" || format === "wps_ooxml"
      ? new OfficeDocumentReader(
          name,
          fingerprint,
          format,
          bytes,
          sections,
          presentation,
        )
      : new SectionDocumentReader(
          name,
          fingerprint,
          format,
          sections,
          () => undefined,
          presentation,
        );
  } catch (cause) {
    if (cause instanceof DocumentReaderError) throw cause;
    const code =
      cause instanceof Error && "code" in cause
        ? String((cause as { code?: unknown }).code)
        : "";
    throw new DocumentReaderError(
      code === "converter_required" ? "converter_required" : "invalid_document",
      code === "converter_required"
        ? "This legacy DOC/WPS variant requires conversion before it can be read."
        : "The DOC/DOCX/WPS document could not be opened.",
      cause,
    );
  }
}

type MobiWorkerChapter = Readonly<{ id: string; html: string }>;
type MobiWorkerResponse =
  | Readonly<{ status: "progress"; completed: number; total: number }>
  | Readonly<{
      status: "complete";
      chapters: ReadonlyArray<MobiWorkerChapter>;
    }>
  | Readonly<{ status: "failed"; message: string }>;

async function openMobiDocument(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  signal: AbortSignal | undefined,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<DocumentReaderSession> {
  if (mobiEncryptionType(bytes) !== 0) {
    throw new DocumentReaderError(
      "drm_unsupported",
      "DRM-protected MOBI/AZW documents are not supported.",
    );
  }
  const chapters = await parseMobiInWorker(name, bytes, signal, report);
  const sections: StoredSection[] = [];
  const retainedBudget = { remainingChars: MARKUP_MAX_RETAINED_CHARS };
  for (const [index, chapter] of chapters.entries()) {
    abortIfNeeded(signal);
    report({
      phase: "sanitizing",
      completedUnits: index,
      totalUnits: chapters.length,
    });
    const next = await sanitizeMarkupSections(
      normalizeDocumentReaderLabel(chapter.id),
      chapter.html,
      true,
      retainedBudget,
    );
    if (sections.length + next.length > DOCUMENT_READER_MAX_SECTIONS) {
      throw new DocumentReaderError(
        "invalid_document",
        "The MOBI section count exceeds the reader limit.",
      );
    }
    sections.push(...next);
    if (index > 0 && index % 8 === 0) await yieldToEventLoop();
  }
  if (sections.length === 0) {
    throw new DocumentReaderError(
      "invalid_document",
      "The MOBI document has no readable chapters.",
    );
  }
  report({
    phase: "indexing",
    completedUnits: chapters.length,
    totalUnits: chapters.length,
  });
  return new SectionDocumentReader(name, fingerprint, "mobi", sections);
}

function parseMobiInWorker(
  name: string,
  bytes: Uint8Array,
  signal: AbortSignal | undefined,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<ReadonlyArray<MobiWorkerChapter>> {
  if (
    typeof Worker === "undefined" ||
    typeof globalThis.document === "undefined"
  ) {
    return Promise.reject(
      new DocumentReaderError(
        "environment_unavailable",
        "MOBI parsing requires the isolated reader worker.",
      ),
    );
  }
  return new Promise((resolve, reject) => {
    const worker = new Worker(
      new URL("./assets/mobi-worker.js", globalThis.document.baseURI),
      { name: "yichen-document-reader-mobi", type: "module" },
    );
    let settled = false;
    const cleanup = () => {
      signal?.removeEventListener("abort", cancel);
      worker.onmessage = null;
      worker.onerror = null;
      worker.terminate();
    };
    const finish = (action: () => void) => {
      if (settled) return;
      settled = true;
      cleanup();
      action();
    };
    const cancel = () =>
      finish(() =>
        reject(
          new DocumentReaderError(
            "aborted",
            "The MOBI open operation was cancelled.",
          ),
        ),
      );
    signal?.addEventListener("abort", cancel, { once: true });
    worker.onmessage = (event: MessageEvent<MobiWorkerResponse>) => {
      const message = event.data;
      if (message.status === "progress") {
        report({
          phase: "parsing",
          completedUnits: message.completed,
          totalUnits: message.total,
        });
        return;
      }
      if (message.status === "failed") {
        finish(() =>
          reject(
            new DocumentReaderError(
              "invalid_document",
              "The MOBI/KF8 document could not be parsed.",
              new Error(message.message),
            ),
          ),
        );
        return;
      }
      finish(() => resolve(message.chapters));
    };
    worker.onerror = (event) =>
      finish(() =>
        reject(
          new DocumentReaderError(
            "invalid_document",
            "The MOBI parser worker failed.",
            new Error(event.message),
          ),
        ),
      );
    if (signal?.aborted === true) {
      cancel();
      return;
    }
    const sourceBytes = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    );
    try {
      worker.postMessage(
        {
          operation: "parse",
          sourceName: name,
          sourceBytes,
          kf8: /\.azw3$/iu.test(name),
        },
        [sourceBytes],
      );
    } catch (cause) {
      finish(() =>
        reject(
          new DocumentReaderError(
            "invalid_document",
            "The MOBI parser worker could not receive the document.",
            cause,
          ),
        ),
      );
    }
  });
}

function mobiEncryptionType(bytes: Uint8Array): number {
  if (bytes.byteLength < 82) {
    throw new DocumentReaderError(
      "invalid_document",
      "The MOBI record table is truncated.",
    );
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const firstRecordOffset = view.getUint32(78, false);
  if (firstRecordOffset < 82 || firstRecordOffset + 14 > bytes.byteLength) {
    throw new DocumentReaderError(
      "invalid_document",
      "The MOBI first record offset is invalid.",
    );
  }
  return view.getUint16(firstRecordOffset + 12, false);
}

function openImageDocument(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
): DocumentReaderSession {
  const url = createReaderImageUrl(
    bytes,
    imageMimeTypeFromContent(name, bytes),
  );
  const sections: ReadonlyArray<StoredSection> = [
    { title: name, text: name, html: null, imageUrl: url },
  ];
  return new SectionDocumentReader(name, fingerprint, "image", sections, () =>
    URL.revokeObjectURL(url),
  );
}

async function openImageArchive(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  signal: AbortSignal | undefined,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<DocumentReaderSession> {
  return openRandomAccessArchiveSource(
    "image_archive",
    name,
    createMemoryDocumentSource(bytes),
    fingerprint,
    signal ?? new AbortController().signal,
    report,
  );
}

function createMemoryDocumentSource(
  bytes: Uint8Array,
): DocumentReaderByteSource {
  let retainedBytes: Uint8Array | null = bytes;
  return Object.freeze({
    sizeBytes: bytes.byteLength,
    maxRangeBytes: Math.min(
      bytes.byteLength,
      DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES,
    ),
    readRange: async (
      offset: number,
      length: number,
      options: Readonly<{ signal?: AbortSignal }> = {},
    ) => {
      abortIfNeeded(options.signal);
      const source = retainedBytes;
      if (source === null) {
        throw new DocumentReaderError(
          "disposed",
          "The in-memory archive source is closed.",
        );
      }
      if (
        !Number.isSafeInteger(offset) ||
        offset < 0 ||
        !Number.isSafeInteger(length) ||
        length < 0 ||
        offset + length > source.byteLength
      ) {
        throw new DocumentReaderError(
          "invalid_document",
          "The image archive requested an invalid source range.",
        );
      }
      return source.slice(offset, offset + length);
    },
    close: async () => {
      retainedBytes = null;
    },
  });
}

function createReaderImageUrl(bytes: Uint8Array, mimeType: string): string {
  if (
    typeof Blob === "undefined" ||
    typeof URL === "undefined" ||
    typeof URL.createObjectURL !== "function"
  ) {
    throw new DocumentReaderError(
      "environment_unavailable",
      "Image object URLs are unavailable in this environment.",
    );
  }
  return URL.createObjectURL(
    new Blob([bytes.slice().buffer], { type: mimeType }),
  );
}

function isReaderImageName(name: string): boolean {
  return /\.(?:apng|avif|bmp|gif|ico|jpe?g|png|webp)$/iu.test(name);
}

function imageMimeType(name: string): string {
  const extension = name.toLowerCase().split(".").pop() ?? "";
  if (extension === "apng") return "image/apng";
  if (extension === "avif") return "image/avif";
  if (extension === "bmp") return "image/bmp";
  if (extension === "gif") return "image/gif";
  if (extension === "ico") return "image/vnd.microsoft.icon";
  if (extension === "jpg" || extension === "jpeg") return "image/jpeg";
  if (extension === "webp") return "image/webp";
  return "image/png";
}

function imageMimeTypeFromContent(name: string, bytes: Uint8Array): string {
  if (startsWith(bytes, [0x89, 0x50, 0x4e, 0x47])) return "image/png";
  if (startsWith(bytes, [0xff, 0xd8, 0xff])) return "image/jpeg";
  if (startsWith(bytes, [0x47, 0x49, 0x46, 0x38])) return "image/gif";
  if (startsWith(bytes, [0x42, 0x4d])) return "image/bmp";
  if (startsWith(bytes, [0x00, 0x00, 0x01, 0x00])) {
    return "image/vnd.microsoft.icon";
  }
  if (
    startsWith(bytes, [0x52, 0x49, 0x46, 0x46]) &&
    new TextDecoder("ascii").decode(bytes.subarray(8, 12)) === "WEBP"
  ) {
    return "image/webp";
  }
  if (
    bytes.byteLength >= 12 &&
    new TextDecoder("ascii").decode(bytes.subarray(4, 8)) === "ftyp"
  ) {
    const decoder = new TextDecoder("ascii");
    if (/^avi[fs]$/u.test(decoder.decode(bytes.subarray(8, 12)))) {
      return "image/avif";
    }
    for (
      let offset = 16;
      offset + 4 <= Math.min(bytes.byteLength, 64);
      offset += 4
    ) {
      if (
        /^avi[fs]$/u.test(decoder.decode(bytes.subarray(offset, offset + 4)))
      ) {
        return "image/avif";
      }
    }
  }
  return imageMimeType(name);
}

function validateRandomAccessImagePages(
  entries: ReadonlyArray<RandomAccessZipEntry>,
): ReadonlyArray<RandomAccessZipEntry> {
  const pages = entries.filter((entry) => !entry.directory);
  if (pages.length === 0 || pages.length > DOCUMENT_READER_MAX_PAGES) {
    throw new DocumentReaderError(
      "invalid_document",
      "The image archive page count exceeds the reader limit.",
    );
  }
  if (pages.some((entry) => !isReaderImageName(entry.path))) {
    throw new DocumentReaderError(
      "invalid_document",
      "A CBZ/ZIP book may contain only supported image pages.",
    );
  }
  return Object.freeze(
    [...pages].sort((left, right) =>
      imageNameCollator.compare(left.path, right.path),
    ),
  );
}

type CachedArchiveImage = Readonly<{ url: string; byteLength: number }>;

class RandomAccessImageArchiveReader implements DocumentReaderSession {
  private disposed = false;
  private disposePromise: Promise<void> | null = null;
  private archive: RandomAccessZipArchive | null;
  private source: DocumentReaderByteSource | null;
  private readonly operationController = new AbortController();
  private readonly operations = new Set<Promise<unknown>>();
  private readonly imageUrls = new Map<number, CachedArchiveImage>();
  private cachedImageBytes = 0;
  private readonly searchableSections: ReadonlyArray<StoredSection>;

  constructor(
    private readonly title: string,
    private readonly fingerprint: string,
    private readonly pages: ReadonlyArray<RandomAccessZipEntry>,
    archive: RandomAccessZipArchive,
    source: DocumentReaderByteSource,
  ) {
    this.archive = archive;
    this.source = source;
    this.searchableSections = Object.freeze(
      pages.map((page) => ({
        title: page.path,
        text: page.path,
        html: null,
        imageUrl: null,
      })),
    );
  }

  snapshot(): DocumentReaderSnapshot {
    this.assertUsable();
    return {
      title: this.title,
      fingerprint: this.fingerprint,
      format: "image_archive",
      pageCount: this.pages.length,
      outline: this.pages.slice(0, DOCUMENT_READER_MAX_SECTIONS).map(
        (page, index): DocumentReaderOutlineEntry => ({
          anchor: sectionAnchor(index),
          label: normalizeDocumentReaderLabel(page.path) ?? `Page ${index + 1}`,
          level: 1,
        }),
      ),
    };
  }

  async read(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    abortIfNeeded(signal);
    return this.startOperation(async () => {
      const index = checkedAnchor(anchor, "section", this.pages.length);
      const page = this.pages[index];
      if (page === undefined) throw invalidAnchor();
      const imageUrl = await this.imageUrl(index, page, signal);
      this.assertUsable();
      abortIfNeeded(signal);
      return {
        anchor: sectionAnchor(index),
        title: page.path,
        text: page.path,
        sanitizedHtml: null,
        imageUrl,
      };
    });
  }

  async renderPdfPage(): Promise<DocumentReaderPage> {
    throw new DocumentReaderError(
      "invalid_anchor",
      "Only PDF sessions can render into a canvas.",
    );
  }

  search(
    query: string,
    limit = 50,
    signal?: AbortSignal,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
    this.assertUsable();
    return this.startOperation(() =>
      searchSections(
        this.searchableSections,
        query,
        limit,
        signal,
        "section",
        () => this.assertUsable(),
      ),
    );
  }

  dispose(): Promise<void> {
    if (this.disposePromise !== null) return this.disposePromise;
    this.disposed = true;
    this.operationController.abort(
      new DocumentReaderError(
        "disposed",
        "The image archive reader session is closed.",
      ),
    );
    this.disposePromise = this.disposeInternal();
    return this.disposePromise;
  }

  private async disposeInternal(): Promise<void> {
    await Promise.allSettled([...this.operations]);
    this.operations.clear();
    this.revokeAllImageUrls();
    const archive = this.archive;
    const source = this.source;
    this.archive = null;
    this.source = null;
    if (source === null) return;
    const cleanupFailures = await closeRandomAccessResources(archive, source);
    if (cleanupFailures.length > 0) {
      throw readerCleanupFailure(
        null,
        cleanupFailures,
        "The image archive reader could not release all resources.",
        "document_reader.image_archive_disposal_failed",
      );
    }
  }

  private async imageUrl(
    index: number,
    page: RandomAccessZipEntry,
    callerSignal: AbortSignal | undefined,
  ): Promise<string> {
    const cached = this.imageUrls.get(index);
    if (cached !== undefined) {
      this.imageUrls.delete(index);
      this.imageUrls.set(index, cached);
      return cached.url;
    }
    const archive = this.archive;
    if (archive === null) {
      throw new DocumentReaderError(
        "disposed",
        "The image archive reader session is closed.",
      );
    }
    const linked = linkAbortSignals(
      this.operationController.signal,
      callerSignal,
    );
    try {
      const bytes = await archive.readEntry(page.id, {
        signal: linked.signal,
      });
      this.assertUsable();
      abortIfNeeded(callerSignal);
      let detected: DocumentReaderFormat;
      try {
        detected = detectDocumentReaderFormat(page.path, "", bytes);
      } catch (cause) {
        throw new DocumentReaderError(
          "invalid_document",
          "An image archive page does not contain a supported image.",
          cause,
        );
      }
      if (detected !== "image") {
        throw new DocumentReaderError(
          "invalid_document",
          "An image archive page does not contain a supported image.",
        );
      }
      const raced = this.imageUrls.get(index);
      if (raced !== undefined) {
        this.imageUrls.delete(index);
        this.imageUrls.set(index, raced);
        return raced.url;
      }
      const url = createReaderImageUrl(
        bytes,
        imageMimeTypeFromContent(page.path, bytes),
      );
      this.imageUrls.set(index, { url, byteLength: bytes.byteLength });
      this.cachedImageBytes += bytes.byteLength;
      this.evictImageUrls();
      return url;
    } catch (cause) {
      if (this.disposed) {
        throw new DocumentReaderError(
          "disposed",
          "The image archive reader session is closed.",
          cause,
        );
      }
      throw normalizeRandomAccessArchiveCause(cause, null);
    } finally {
      linked.release();
    }
  }

  private evictImageUrls(): void {
    while (
      this.imageUrls.size > IMAGE_ARCHIVE_LAZY_CACHE_MAX_PAGES ||
      this.cachedImageBytes > IMAGE_ARCHIVE_LAZY_CACHE_MAX_BYTES
    ) {
      const oldestIndex = this.imageUrls.keys().next().value;
      if (typeof oldestIndex !== "number") return;
      const oldest = this.imageUrls.get(oldestIndex);
      this.imageUrls.delete(oldestIndex);
      if (oldest !== undefined) {
        this.cachedImageBytes -= oldest.byteLength;
        URL.revokeObjectURL(oldest.url);
      }
    }
  }

  private revokeAllImageUrls(): void {
    for (const cached of this.imageUrls.values()) {
      URL.revokeObjectURL(cached.url);
    }
    this.imageUrls.clear();
    this.cachedImageBytes = 0;
  }

  private assertUsable(): void {
    if (this.disposed) {
      throw new DocumentReaderError(
        "disposed",
        "The image archive reader session is closed.",
      );
    }
  }

  private startOperation<T>(start: () => Promise<T>): Promise<T> {
    return startBoundedReaderOperation(this.operations, start);
  }
}

const DOCX_PREVIEW_CLASS_NAME = "yichen-docx";
const DOCX_PREVIEW_MAX_DOM_NODES = 250_000;
const DOCX_PREVIEW_ALLOWED_DATA_URL =
  /^data:(?:font\/(?:otf|ttf|woff|woff2)|image\/(?:apng|avif|bmp|gif|jpeg|png|webp))(?:;[^,]*)?,/iu;

class OfficeDocumentReader implements DocumentReaderSession {
  private disposed = false;
  private disposePromise: Promise<void> | null = null;
  private readonly operations = new Set<Promise<unknown>>();
  private readonly renderedHosts = new Set<HTMLElement>();
  private renderTail: Promise<void> = Promise.resolve();

  constructor(
    private readonly title: string,
    private readonly fingerprint: string,
    private readonly format: Extract<
      DocumentReaderFormat,
      "docx" | "wps_ooxml"
    >,
    private readonly bytes: Uint8Array,
    private readonly sections: ReadonlyArray<StoredSection>,
    private readonly presentation: NonNullable<
      DocumentReaderSnapshot["presentation"]
    >,
  ) {}

  snapshot(): DocumentReaderSnapshot {
    this.assertUsable();
    return {
      title: this.title,
      fingerprint: this.fingerprint,
      format: this.format,
      pageCount: 1,
      outline: this.sections
        .filter((section) => section.title !== null)
        .map((section) => ({
          anchor: sectionAnchor(0),
          label: section.title ?? this.title,
          level: 1,
        }))
        .slice(0, DOCUMENT_READER_MAX_SECTIONS),
      presentation: this.presentation,
    };
  }

  read(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    return this.startOperation(async () => {
      abortIfNeeded(signal);
      checkedAnchor(anchor, "section", 1);
      return this.previewPage();
    });
  }

  async renderPdfPage(): Promise<DocumentReaderPage> {
    throw new DocumentReaderError(
      "invalid_anchor",
      "Only PDF sessions can render into a canvas.",
    );
  }

  renderOfficeDocument(
    host: HTMLElement,
    anchor: DocumentReaderAnchor,
    scalePercent: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    checkedAnchor(anchor, "section", 1);
    validateScalePercent(scalePercent);
    return this.startOperation(() => {
      const run = () =>
        this.renderOfficeDocumentSerialized(host, scalePercent, signal);
      const task = this.renderTail.then(run, run);
      this.renderTail = task.then(
        () => undefined,
        () => undefined,
      );
      return task;
    });
  }

  search(
    query: string,
    limit = 50,
    signal?: AbortSignal,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
    this.assertUsable();
    return this.startOperation(async () => {
      const results = await searchSections(
        this.sections,
        query,
        limit,
        signal,
        "section",
        () => this.assertUsable(),
      );
      return results.map((result) => ({
        ...result,
        anchor: sectionAnchor(0),
      }));
    });
  }

  async dispose(): Promise<void> {
    if (this.disposePromise !== null) return this.disposePromise;
    this.disposed = true;
    this.disposePromise = Promise.allSettled([
      this.renderTail,
      ...this.operations,
    ]).then(() => {
      for (const host of this.renderedHosts) clearDocxPreviewHost(host);
      this.renderedHosts.clear();
    });
    return this.disposePromise;
  }

  private async renderOfficeDocumentSerialized(
    host: HTMLElement,
    scalePercent: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    abortIfNeeded(signal);
    const mount = prepareDocxPreviewHost(host);
    this.renderedHosts.add(host);
    try {
      const { renderAsync } = await import("docx-preview");
      abortIfNeeded(signal);
      await renderAsync(this.bytes, mount.body, mount.styles, {
        breakPages: true,
        className: DOCX_PREVIEW_CLASS_NAME,
        debug: false,
        experimental: false,
        hideWrapperOnPrint: false,
        ignoreFonts: false,
        ignoreHeight: false,
        ignoreLastRenderedPageBreak: false,
        ignoreWidth: false,
        inWrapper: true,
        renderAltChunks: false,
        renderChanges: false,
        renderComments: false,
        renderEndnotes: true,
        renderFooters: true,
        renderFootnotes: true,
        renderHeaders: true,
        trimXmlDeclaration: true,
        useBase64URL: true,
      });
      abortIfNeeded(signal);
      sanitizeDocxPreview(mount.root);
      const pageCount = mount.body.querySelectorAll(
        `section.${DOCX_PREVIEW_CLASS_NAME}`,
      ).length;
      const nodeCount = mount.body.querySelectorAll("*").length;
      if (
        pageCount < 1 ||
        pageCount > DOCUMENT_READER_MAX_PAGES ||
        nodeCount > DOCX_PREVIEW_MAX_DOM_NODES
      ) {
        throw new DocumentReaderError(
          "invalid_document",
          "The DOCX preview exceeds the reader rendering limit.",
        );
      }
      mount.body.style.setProperty("zoom", String(scalePercent / 100));
      return this.previewPage();
    } catch (cause) {
      clearDocxPreviewHost(host);
      if (cause instanceof DocumentReaderError) throw cause;
      throw new DocumentReaderError(
        "render_failed",
        "The DOCX page preview could not be rendered.",
        cause,
      );
    }
  }

  private previewPage(): DocumentReaderPage {
    const text = this.sections
      .map((section) => section.text)
      .join("\n")
      .slice(0, DOCUMENT_READER_MAX_SECTION_CHARS);
    return {
      anchor: sectionAnchor(0),
      title:
        this.sections.find((section) => section.title !== null)?.title ?? null,
      text,
      sanitizedHtml: null,
      imageUrl: null,
    };
  }

  private assertUsable(): void {
    if (this.disposed) {
      throw new DocumentReaderError(
        "disposed",
        "The document reader session is closed.",
      );
    }
  }

  private startOperation<T>(start: () => Promise<T>): Promise<T> {
    return startBoundedReaderOperation(this.operations, start);
  }
}

function prepareDocxPreviewHost(host: HTMLElement): Readonly<{
  body: HTMLDivElement;
  root: ShadowRoot;
  styles: HTMLDivElement;
}> {
  const root = host.shadowRoot ?? host.attachShadow({ mode: "open" });
  root.replaceChildren();
  const styles = document.createElement("div");
  const body = document.createElement("div");
  body.className = "yichen-docx-preview";
  const chrome = document.createElement("style");
  chrome.textContent = `
    :host { display: block; width: max-content; min-width: 100%; color: #202124; }
    .yichen-docx-preview { width: max-content; min-width: 100%; transform-origin: top left; }
    .${DOCX_PREVIEW_CLASS_NAME}-wrapper {
      display: flex !important;
      flex-direction: column;
      align-items: center;
      gap: 18px;
      min-width: 100%;
      padding: 0 0 18px !important;
      background: transparent !important;
    }
    section.${DOCX_PREVIEW_CLASS_NAME} {
      margin: 0 !important;
      border: 1px solid rgb(208 211 217);
      box-shadow: 0 3px 12px rgb(0 0 0 / 14%);
    }
  `;
  root.append(styles, body, chrome);
  return { body, root, styles };
}

function clearDocxPreviewHost(host: HTMLElement): void {
  host.replaceChildren();
  host.shadowRoot?.replaceChildren();
}

function sanitizeDocxPreview(root: ShadowRoot): void {
  for (const blocked of root.querySelectorAll(
    "base, button, embed, form, iframe, input, link, meta, object, script, textarea, audio, video",
  )) {
    blocked.remove();
  }
  for (const style of root.querySelectorAll("style")) {
    if (/@import|(?:javascript|file|https?):/iu.test(style.textContent ?? "")) {
      style.remove();
    }
  }
  for (const element of root.querySelectorAll<HTMLElement>("*")) {
    for (const attribute of [...element.attributes]) {
      const name = attribute.name.toLowerCase();
      if (name.startsWith("on")) {
        element.removeAttribute(attribute.name);
        continue;
      }
      if (name === "href" || name === "xlink:href") {
        if (!attribute.value.startsWith("#")) {
          element.removeAttribute(attribute.name);
        }
        continue;
      }
      if (
        (name === "src" || name === "poster") &&
        !DOCX_PREVIEW_ALLOWED_DATA_URL.test(attribute.value)
      ) {
        element.removeAttribute(attribute.name);
      }
    }
    for (const property of [...element.style]) {
      const value = element.style.getPropertyValue(property);
      if (
        /url\(/iu.test(value) &&
        !DOCX_PREVIEW_ALLOWED_DATA_URL.test(
          value.replace(/^.*?url\(["']?/iu, "").replace(/["']?\).*$/u, ""),
        )
      ) {
        element.style.removeProperty(property);
      }
    }
  }
}

class SectionDocumentReader implements DocumentReaderSession {
  private disposed = false;
  private disposePromise: Promise<void> | null = null;
  private readonly operations = new Set<Promise<unknown>>();

  constructor(
    private readonly title: string,
    private readonly fingerprint: string,
    private readonly format: Exclude<DocumentReaderFormat, "pdf">,
    private readonly sections: ReadonlyArray<StoredSection>,
    private readonly releaseResources: () => void = () => undefined,
    private readonly presentation?: DocumentReaderSnapshot["presentation"],
  ) {}

  snapshot(): DocumentReaderSnapshot {
    this.assertUsable();
    return {
      title: this.title,
      fingerprint: this.fingerprint,
      format: this.format,
      pageCount: this.sections.length,
      outline: this.sections
        .map((section, index) => ({
          anchor: sectionAnchor(index),
          label: section.title ?? `第 ${index + 1} 节`,
          level: 1,
        }))
        .slice(0, DOCUMENT_READER_MAX_SECTIONS),
      ...(this.presentation === undefined
        ? {}
        : { presentation: this.presentation }),
    };
  }

  async read(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    abortIfNeeded(signal);
    return this.startOperation(async () => {
      abortIfNeeded(signal);
      const index = checkedAnchor(anchor, "section", this.sections.length);
      const section = this.sections[index];
      if (section === undefined) throw invalidAnchor();
      return {
        anchor: sectionAnchor(index),
        title: section.title,
        text: section.text,
        sanitizedHtml: section.html,
        imageUrl: section.imageUrl ?? null,
        ...(section.textExtraction ? { textExtraction: section.textExtraction } : {}),
      };
    });
  }

  async renderPdfPage(): Promise<DocumentReaderPage> {
    throw new DocumentReaderError(
      "invalid_anchor",
      "Only PDF sessions can render into a canvas.",
    );
  }

  async search(
    query: string,
    limit = 50,
    signal?: AbortSignal,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
    this.assertUsable();
    return this.startOperation(() =>
      searchSections(this.sections, query, limit, signal, "section", () =>
        this.assertUsable(),
      ),
    );
  }

  async dispose(): Promise<void> {
    if (this.disposePromise !== null) return this.disposePromise;
    this.disposed = true;
    this.disposePromise = Promise.allSettled([...this.operations]).then(() => {
      this.releaseResources();
    });
    return this.disposePromise;
  }

  private assertUsable(): void {
    if (this.disposed) {
      throw new DocumentReaderError(
        "disposed",
        "The document reader session is closed.",
      );
    }
  }

  private startOperation<T>(start: () => Promise<T>): Promise<T> {
    return startBoundedReaderOperation(this.operations, start);
  }
}

class PdfDocumentReader implements DocumentReaderSession {
  private disposed = false;
  private disposePromise: Promise<void> | null = null;
  private readonly renderTasks = new Set<PdfRenderTask>();
  private readonly renderTasksByCanvas = new Map<
    HTMLCanvasElement,
    PdfRenderTask
  >();
  private readonly renderTailsByCanvas = new Map<
    HTMLCanvasElement,
    Promise<void>
  >();
  private readonly renderGenerationByCanvas = new Map<
    HTMLCanvasElement,
    number
  >();
  private pendingRenderCalls = 0;
  private readonly textReaders = new Set<
    ReadableStreamDefaultReader<unknown>
  >();
  private readonly textOperations = new Set<Promise<string>>();
  private readonly sessionOperations = new Set<Promise<unknown>>();
  private readonly pageText = new Map<number, string>();
  private readonly pageExtraction = new Map<number, DocumentReaderTextExtraction>();

  constructor(
    private readonly title: string,
    private readonly fingerprint: string,
    private readonly document: PdfDocument,
    private readonly outline: ReadonlyArray<DocumentReaderOutlineEntry>,
    private readonly releaseSource: (() => Promise<void>) | null = null,
  ) {}

  snapshot(): DocumentReaderSnapshot {
    this.assertUsable();
    return {
      title: this.title,
      fingerprint: this.fingerprint,
      format: "pdf",
      pageCount: this.document.numPages,
      outline: this.outline,
    };
  }

  read(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    return this.startSessionOperation(() => this.readPage(anchor, signal));
  }

  private async readPage(
    anchor: DocumentReaderAnchor,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    abortIfNeeded(signal);
    const index = checkedAnchor(anchor, "page", this.document.numPages);
    const text = await this.textForPage(index, signal);
    abortIfNeeded(signal);
    return {
      anchor: pageAnchor(index),
      title: `第 ${index + 1} 页`,
      text,
      sanitizedHtml: null,
      imageUrl: null,
      ...(this.pageExtraction.has(index) ? { textExtraction: this.pageExtraction.get(index)! } : {}),
    };
  }

  async renderPdfPage(
    canvas: HTMLCanvasElement,
    anchor: DocumentReaderAnchor,
    scalePercent: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    this.assertUsable();
    abortIfNeeded(signal);
    checkedAnchor(anchor, "page", this.document.numPages);
    validateScalePercent(scalePercent);
    if (this.pendingRenderCalls >= DOCUMENT_READER_MAX_PENDING_RENDERS) {
      throw readerCapacityError();
    }
    if (
      !this.renderTailsByCanvas.has(canvas) &&
      this.renderTailsByCanvas.size >= DOCUMENT_READER_MAX_CONCURRENT_RENDERS
    ) {
      throw readerCapacityError();
    }
    const generation = (this.renderGenerationByCanvas.get(canvas) ?? 0) + 1;
    this.pendingRenderCalls += 1;
    this.renderGenerationByCanvas.set(canvas, generation);
    this.renderTasksByCanvas.get(canvas)?.cancel();
    const previousTail =
      this.renderTailsByCanvas.get(canvas) ?? Promise.resolve();
    const result = previousTail.then(() =>
      this.renderPdfPageSerialized(
        canvas,
        anchor,
        scalePercent,
        generation,
        signal,
      ),
    );
    const tail = result.then(
      () => undefined,
      () => undefined,
    );
    this.renderTailsByCanvas.set(canvas, tail);
    try {
      return await result;
    } finally {
      this.pendingRenderCalls -= 1;
      if (this.renderTailsByCanvas.get(canvas) === tail) {
        this.renderTailsByCanvas.delete(canvas);
        this.renderGenerationByCanvas.delete(canvas);
      }
    }
  }

  private async renderPdfPageSerialized(
    canvas: HTMLCanvasElement,
    anchor: DocumentReaderAnchor,
    scalePercent: number,
    generation: number,
    signal?: AbortSignal,
  ): Promise<DocumentReaderPage> {
    abortIfNeeded(signal);
    this.assertCurrentRender(canvas, generation);
    const index = checkedAnchor(anchor, "page", this.document.numPages);
    let page: Awaited<ReturnType<PdfDocument["getPage"]>>;
    try {
      page = await this.document.getPage(index + 1);
    } catch (cause) {
      if (this.disposed) {
        throw new DocumentReaderError(
          "disposed",
          "The PDF reader session is closed.",
          cause,
        );
      }
      throw cause;
    }
    try {
      abortIfNeeded(signal);
      this.assertCurrentRender(canvas, generation);
      const viewport = page.getViewport({ scale: scalePercent / 100 });
      const width = Math.max(1, Math.ceil(viewport.width));
      const height = Math.max(1, Math.ceil(viewport.height));
      if (width * height > 24_000_000) {
        throw new DocumentReaderError(
          "render_failed",
          "The rendered PDF page exceeds the pixel budget.",
        );
      }
      canvas.width = width;
      canvas.height = height;
      const context = canvas.getContext("2d", { alpha: false });
      if (context === null) {
        throw new DocumentReaderError(
          "environment_unavailable",
          "Canvas rendering is unavailable.",
        );
      }
      const task = page.render({ canvasContext: context, viewport });
      const cancelOnAbort = () => task.cancel();
      this.renderTasks.add(task);
      this.renderTasksByCanvas.set(canvas, task);
      signal?.addEventListener("abort", cancelOnAbort, { once: true });
      if (signal?.aborted === true) task.cancel();
      try {
        await task.promise;
        abortIfNeeded(signal);
        this.assertCurrentRender(canvas, generation);
      } catch (cause) {
        if (this.disposed) {
          throw new DocumentReaderError(
            "disposed",
            "The PDF session was closed.",
          );
        }
        if (this.renderGenerationByCanvas.get(canvas) !== generation) {
          throw new DocumentReaderError(
            "aborted",
            "The PDF render was superseded.",
          );
        }
        if (signal?.aborted === true) {
          throw new DocumentReaderError(
            "aborted",
            "The PDF render was cancelled.",
          );
        }
        throw new DocumentReaderError(
          "render_failed",
          "The PDF page could not be rendered.",
          cause,
        );
      } finally {
        signal?.removeEventListener("abort", cancelOnAbort);
        this.renderTasks.delete(task);
        if (this.renderTasksByCanvas.get(canvas) === task) {
          this.renderTasksByCanvas.delete(canvas);
        }
      }
      return await this.readPage(pageAnchor(index), signal);
    } finally {
      page.cleanup();
    }
  }

  search(
    query: string,
    limit = 50,
    signal?: AbortSignal,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
    this.assertUsable();
    return this.startSessionOperation(() =>
      this.searchPages(query, limit, signal),
    );
  }

  private async searchPages(
    query: string,
    limit: number,
    signal: AbortSignal | undefined,
  ): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
    const normalized = checkedSearch(query, limit);
    const results: DocumentReaderSearchResult[] = [];
    for (
      let index = 0;
      index < this.document.numPages && results.length < limit;
      index += 1
    ) {
      this.assertUsable();
      abortIfNeeded(signal);
      const text = await this.textForPage(index, signal);
      appendMatches(results, text, normalized, limit, pageAnchor(index));
    }
    return results;
  }

  dispose(): Promise<void> {
    if (this.disposePromise !== null) return this.disposePromise;
    this.disposePromise = this.disposeInternal();
    return this.disposePromise;
  }

  private async disposeInternal(): Promise<void> {
    this.disposed = true;
    const renderTails = [...this.renderTailsByCanvas.values()];
    const textOperations = [...this.textOperations];
    const sessionOperations = [...this.sessionOperations];
    for (const task of this.renderTasks) task.cancel();
    const textCancellations = [...this.textReaders].map((reader) =>
      reader.cancel("document_reader.session_disposed").catch(() => undefined),
    );
    await Promise.allSettled([
      ...renderTails,
      ...textOperations,
      ...sessionOperations,
      ...textCancellations,
    ]);
    const cleanupFailures: unknown[] = [];
    try {
      await this.document.destroy();
    } catch (cause) {
      cleanupFailures.push(cause);
    }
    if (this.releaseSource !== null) {
      try {
        await this.releaseSource();
      } catch (cause) {
        cleanupFailures.push(cause);
      }
    }
    this.renderTasks.clear();
    this.renderTasksByCanvas.clear();
    this.renderTailsByCanvas.clear();
    this.renderGenerationByCanvas.clear();
    this.textReaders.clear();
    this.textOperations.clear();
    this.sessionOperations.clear();
    this.pageText.clear();
    this.pageExtraction.clear();
    if (cleanupFailures.length > 0) {
      throw new DocumentReaderError(
        "dispose_failed",
        "The PDF worker could not be fully released.",
        new AggregateError(
          cleanupFailures,
          "document_reader.pdf_disposal_failed",
        ),
      );
    }
  }

  private textForPage(index: number, signal?: AbortSignal): Promise<string> {
    const operation = this.readTextForPage(index, signal);
    this.textOperations.add(operation);
    void operation.then(
      () => this.textOperations.delete(operation),
      () => this.textOperations.delete(operation),
    );
    return operation;
  }

  private async readTextForPage(
    index: number,
    signal?: AbortSignal,
  ): Promise<string> {
    this.assertUsable();
    abortIfNeeded(signal);
    const cached = this.pageText.get(index);
    if (cached !== undefined) {
      this.pageText.delete(index);
      this.pageText.set(index, cached);
      return cached;
    }
    const page = await this.document.getPage(index + 1);
    try {
      const reader = page
        .streamTextContent({
          disableNormalization: false,
        })
        .getReader();
      const cancelOnAbort = () => {
        void reader
          .cancel("document_reader.text_aborted")
          .catch(() => undefined);
      };
      this.textReaders.add(reader);
      signal?.addEventListener("abort", cancelOnAbort, { once: true });
      if (signal?.aborted === true) cancelOnAbort();
      let streamFinished = false;
      let itemCount = 0;
      let text = "";
      const itemRanges: PdfTextItemRange[] = [];
      let textBudgetReached = false;
      try {
        while (text.length < DOCUMENT_READER_MAX_SECTION_CHARS) {
          abortIfNeeded(signal);
          const chunk = await reader.read();
          if (chunk.done) {
            streamFinished = true;
            break;
          }
          const items = (chunk.value as { items?: ReadonlyArray<unknown> })
            .items;
          if (!Array.isArray(items)) {
            throw new DocumentReaderError(
              "invalid_document",
              "The PDF text stream returned an invalid chunk.",
            );
          }
          for (const item of items) {
            itemCount += 1;
            if (itemCount > PDF_PAGE_TEXT_ITEM_LIMIT) break;
            if (
              item === null ||
              typeof item !== "object" ||
              !("str" in item) ||
              typeof item.str !== "string" ||
              item.str.length === 0
            ) {
              continue;
            }
            const remaining = DOCUMENT_READER_MAX_SECTION_CHARS - text.length;
            if (remaining <= 0) break;
            const addition = `${text.length === 0 ? "" : " "}${item.str}`;
            const additionEnd = safeUtf16End(addition, 0, remaining);
            const itemStart = text.length + (text.length === 0 ? 0 : 1);
            // One overflow sentinel bounds metadata without changing text extraction.
            if (itemRanges.length <= MAX_PDF_TEXT_GEOMETRY_RUNS) itemRanges.push({ itemIndex: itemCount - 1,
              start: Math.min(itemStart, text.length + additionEnd), end: text.length + additionEnd, geometry: pdfTextGeometry(item) });
            text += addition.slice(0, additionEnd);
            if (additionEnd < addition.length) {
              textBudgetReached = true;
              break;
            }
          }
          if (
            itemCount > PDF_PAGE_TEXT_ITEM_LIMIT ||
            textBudgetReached ||
            text.length >= DOCUMENT_READER_MAX_SECTION_CHARS
          ) {
            await reader.cancel("document_reader.text_budget_reached");
            streamFinished = true;
            break;
          }
        }
      } finally {
        signal?.removeEventListener("abort", cancelOnAbort);
        if (!streamFinished) {
          try {
            await reader.cancel("document_reader.text_read_stopped");
          } catch {
            // Preserve the stream read or cancellation error.
          }
        }
        this.textReaders.delete(reader);
        reader.releaseLock();
      }
      this.assertUsable();
      abortIfNeeded(signal);
      const extraction = pdfTextExtraction(text, itemRanges, index,
        itemCount <= PDF_PAGE_TEXT_ITEM_LIMIT && !textBudgetReached && text.length < DOCUMENT_READER_MAX_SECTION_CHARS);
      text = text.replace(/\s+/gu, " ").trim();
      this.pageExtraction.set(index, extraction);
      this.pageText.set(index, text);
      while (this.pageText.size > PDF_PAGE_TEXT_CACHE_LIMIT) {
        const oldest = this.pageText.keys().next().value;
        if (oldest === undefined) break;
        this.pageText.delete(oldest);
        this.pageExtraction.delete(oldest);
      }
      return text;
    } catch (cause) {
      if (
        this.disposed &&
        !(cause instanceof DocumentReaderError && cause.code === "disposed")
      ) {
        throw new DocumentReaderError(
          "disposed",
          "The PDF reader session is closed.",
          cause,
        );
      }
      throw cause;
    } finally {
      page.cleanup();
    }
  }

  private assertUsable(): void {
    if (this.disposed) {
      throw new DocumentReaderError(
        "disposed",
        "The PDF reader session is closed.",
      );
    }
  }

  private assertCurrentRender(
    canvas: HTMLCanvasElement,
    generation: number,
  ): void {
    this.assertUsable();
    if (this.renderGenerationByCanvas.get(canvas) !== generation) {
      throw new DocumentReaderError(
        "aborted",
        "The PDF render was superseded.",
      );
    }
  }

  private startSessionOperation<T>(start: () => Promise<T>): Promise<T> {
    return startBoundedReaderOperation(this.sessionOperations, start);
  }
}

async function openPdf(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  signal?: AbortSignal,
): Promise<DocumentReaderSession> {
  return openPdfWithModuleLoader(
    name,
    bytes,
    fingerprint,
    () => import("pdfjs-dist/legacy/build/pdf.mjs"),
    signal,
  );
}

async function openPdfSource(
  name: string,
  source: DocumentReaderByteSource,
  fingerprint: string,
  signal: AbortSignal,
): Promise<DocumentReaderSession> {
  if (pendingPdfOpens >= DOCUMENT_READER_MAX_SESSIONS) {
    throw new DocumentReaderError(
      "capacity_reached",
      "The PDF open queue has reached its limit.",
    );
  }
  pendingPdfOpens += 1;
  const run = () =>
    openPdfSourceExclusive(
      name,
      source,
      fingerprint,
      signal,
      () => import("pdfjs-dist/legacy/build/pdf.mjs"),
    );
  const task = pdfOpenTail.then(run, run);
  pdfOpenTail = task.then(
    () => undefined,
    () => undefined,
  );
  return task.finally(() => {
    pendingPdfOpens -= 1;
  });
}

async function openPdfSourceExclusive(
  name: string,
  source: DocumentReaderByteSource,
  fingerprint: string,
  signal: AbortSignal,
  loadModule: () => Promise<PdfJsModule>,
): Promise<DocumentReaderSession> {
  await retryFailedPartialPdfTeardowns();
  let loading: PdfLoadingTask | null = null;
  let pdfDocument: PdfDocument | null = null;
  let range: ReturnType<typeof createPdfRangeTransport> | null = null;
  let sourceOwned = true;
  try {
    abortIfNeeded(signal);
    const module = await loadModule();
    if (typeof globalThis.document !== "undefined") {
      module.GlobalWorkerOptions.workerSrc = new URL(
        "./assets/pdf.worker.mjs",
        globalThis.document.baseURI,
      ).href;
    }
    range = createPdfRangeTransport(module, source, signal);
    loading = module.getDocument({
      range: range.transport,
      length: source.sizeBytes,
      disableAutoFetch: true,
      disableStream: true,
      isEvalSupported: false,
      maxImageSize: 24_000_000,
      canvasMaxAreaInBytes: 96_000_000,
      useSystemFonts: true,
    });
    pdfDocument = await Promise.race([loading.promise, range.failure]);
    loading = null;
    if (
      pdfDocument.numPages < 1 ||
      pdfDocument.numPages > DOCUMENT_READER_MAX_PAGES
    ) {
      throw new DocumentReaderError(
        "invalid_document",
        "The PDF page count exceeds the reader limit.",
      );
    }
    const outline = await pdfOutline(pdfDocument);
    abortIfNeeded(signal);
    const ownedRange = range;
    const session = new PdfDocumentReader(
      name,
      fingerprint,
      pdfDocument,
      outline,
      () => ownedRange.release(),
    );
    pdfDocument = null;
    range = null;
    sourceOwned = false;
    return session;
  } catch (cause) {
    const partialResource = pdfDocument ?? loading;
    let cleanupFailure: unknown;
    if (partialResource !== null) {
      try {
        await partialResource.destroy();
      } catch (error) {
        cleanupFailure = error;
      }
    }
    if (range !== null) {
      try {
        await range.release();
        sourceOwned = false;
      } catch (error) {
        cleanupFailure ??= error;
      }
    } else if (sourceOwned) {
      await source.close().catch((error) => {
        cleanupFailure ??= error;
      });
      sourceOwned = false;
    }
    if (cleanupFailure !== undefined) {
      throw new DocumentReaderError(
        "dispose_failed",
        "The failed ranged PDF open could not release its resources.",
        new AggregateError(
          [cause, cleanupFailure],
          "document_reader.ranged_pdf_disposal_failed",
        ),
      );
    }
    if (cause instanceof DocumentReaderError) throw cause;
    const message = cause instanceof Error ? cause.message : "";
    throw new DocumentReaderError(
      /password/iu.test(message) ? "drm_unsupported" : "invalid_document",
      /password/iu.test(message)
        ? "Password-protected PDF documents are not supported."
        : "The PDF document could not be opened.",
      cause,
    );
  }
}

/** @internal Test seam for ranged PDF ownership and teardown ordering. */
export function openPdfSourceForTesting(
  name: string,
  source: DocumentReaderByteSource,
  fingerprint: string,
  signal: AbortSignal,
  loadModule: () => Promise<PdfJsModule>,
): Promise<DocumentReaderSession> {
  return openPdfSourceExclusive(name, source, fingerprint, signal, loadModule);
}

function createPdfRangeTransport(
  module: PdfJsModule,
  source: DocumentReaderByteSource,
  callerSignal: AbortSignal,
): Readonly<{
  transport: InstanceType<PdfJsModule["PDFDataRangeTransport"]>;
  failure: Promise<never>;
  release(): Promise<void>;
}> {
  const controller = new AbortController();
  const operations = new Set<Promise<void>>();
  let rejectFailure!: (error: unknown) => void;
  let failed = false;
  let released = false;
  const failure = new Promise<never>((_resolve, reject) => {
    rejectFailure = reject;
  });
  const fail = (error: unknown) => {
    if (failed || released) return;
    failed = true;
    controller.abort();
    rejectFailure(error);
  };
  const abortFromCaller = () =>
    fail(
      new DocumentReaderError(
        "aborted",
        "The ranged PDF open operation was cancelled.",
      ),
    );
  callerSignal.addEventListener("abort", abortFromCaller, { once: true });

  class SourceRangeTransport extends module.PDFDataRangeTransport {
    constructor() {
      super(source.sizeBytes, null, true);
    }

    override requestDataRange(begin: number, end: number): void {
      if (
        released ||
        failed ||
        !Number.isSafeInteger(begin) ||
        !Number.isSafeInteger(end) ||
        begin < 0 ||
        end <= begin ||
        end > source.sizeBytes
      ) {
        if (!released && !failed) {
          fail(
            new DocumentReaderError(
              "invalid_document",
              "PDF.js requested an invalid source range.",
            ),
          );
        }
        return;
      }
      const operation = (async () => {
        let offset = begin;
        while (offset < end) {
          const requestedBytes = Math.min(
            source.maxRangeBytes,
            DOCUMENT_READER_ARCHIVE_MAX_RANGE_BYTES,
            end - offset,
          );
          const bytes = await source.readRange(offset, requestedBytes, {
            signal: controller.signal,
          });
          if (
            !(bytes instanceof Uint8Array) ||
            bytes.byteLength !== requestedBytes
          ) {
            throw new DocumentReaderError(
              "invalid_document",
              "The ranged PDF source returned an incomplete chunk.",
            );
          }
          this.onDataRange(offset, bytes);
          offset += bytes.byteLength;
          this.onDataProgress(offset, source.sizeBytes);
        }
      })();
      operations.add(operation);
      void operation.then(
        () => operations.delete(operation),
        (error) => {
          operations.delete(operation);
          if (!controller.signal.aborted) fail(error);
        },
      );
    }

    override abort(): void {
      controller.abort();
    }
  }

  const transport = new SourceRangeTransport();
  return Object.freeze({
    transport,
    failure,
    release: async () => {
      if (released) return;
      released = true;
      callerSignal.removeEventListener("abort", abortFromCaller);
      controller.abort();
      await Promise.allSettled([...operations]);
      operations.clear();
      await source.close();
    },
  });
}

/** @internal Test seam for partial-open PDF ownership failures. */
export function openPdfForTesting(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  loadModule: () => Promise<PdfJsModule>,
  signal?: AbortSignal,
): Promise<DocumentReaderSession> {
  return openPdfWithModuleLoader(name, bytes, fingerprint, loadModule, signal);
}

async function openPdfWithModuleLoader(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  loadModule: () => Promise<PdfJsModule>,
  signal?: AbortSignal,
): Promise<DocumentReaderSession> {
  abortIfNeeded(signal);
  if (pendingPdfOpens >= DOCUMENT_READER_MAX_SESSIONS) {
    throw new DocumentReaderError(
      "capacity_reached",
      "The PDF open queue has reached its limit.",
    );
  }
  pendingPdfOpens += 1;
  const run = () =>
    openPdfWithModuleLoaderExclusive(
      name,
      bytes,
      fingerprint,
      loadModule,
      signal,
    );
  const task = pdfOpenTail.then(run, run);
  pdfOpenTail = task.then(
    () => undefined,
    () => undefined,
  );
  return task.finally(() => {
    pendingPdfOpens -= 1;
  });
}

async function openPdfWithModuleLoaderExclusive(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
  loadModule: () => Promise<PdfJsModule>,
  signal?: AbortSignal,
): Promise<DocumentReaderSession> {
  await retryFailedPartialPdfTeardowns();
  let loading: PdfLoadingTask | null = null;
  let pdfDocument: PdfDocument | null = null;
  try {
    abortIfNeeded(signal);
    const module = await loadModule();
    abortIfNeeded(signal);
    if (typeof globalThis.document !== "undefined") {
      module.GlobalWorkerOptions.workerSrc = new URL(
        "./assets/pdf.worker.mjs",
        globalThis.document.baseURI,
      ).href;
    }
    loading = module.getDocument({
      data: bytes,
      isEvalSupported: false,
      maxImageSize: 24_000_000,
      canvasMaxAreaInBytes: 96_000_000,
      useSystemFonts: true,
    });
    pdfDocument = await waitForPdfLoading(loading, signal);
    abortIfNeeded(signal);
    loading = null;
    if (
      pdfDocument.numPages < 1 ||
      pdfDocument.numPages > DOCUMENT_READER_MAX_PAGES
    ) {
      throw new DocumentReaderError(
        "invalid_document",
        "The PDF page count exceeds the reader limit.",
      );
    }
    const outline = await pdfOutline(pdfDocument);
    abortIfNeeded(signal);
    const session = new PdfDocumentReader(
      name,
      fingerprint,
      pdfDocument,
      outline,
    );
    pdfDocument = null;
    return session;
  } catch (cause) {
    const partialResource = pdfDocument ?? loading;
    try {
      if (partialResource !== null) await partialResource.destroy();
    } catch (cleanupCause) {
      failedPartialPdfTeardowns.add(partialResource as PartialPdfResource);
      throw new DocumentReaderError(
        "dispose_failed",
        "The failed PDF open could not release its worker resources.",
        new AggregateError(
          [cause, cleanupCause],
          "document_reader.partial_pdf_disposal_failed",
        ),
      );
    }
    if (cause instanceof DocumentReaderError) throw cause;
    const message = cause instanceof Error ? cause.message : "";
    throw new DocumentReaderError(
      /password/iu.test(message) ? "drm_unsupported" : "invalid_document",
      /password/iu.test(message)
        ? "Password-protected PDF documents are not supported."
        : "The PDF document could not be opened.",
      cause,
    );
  }
}

async function waitForPdfLoading(
  loading: PdfLoadingTask,
  signal: AbortSignal | undefined,
): Promise<PdfDocument> {
  if (signal === undefined) return loading.promise;
  abortIfNeeded(signal);
  let rejectAborted!: (cause: DocumentReaderError) => void;
  const aborted = new Promise<never>((_resolve, reject) => {
    rejectAborted = reject;
  });
  const abort = () =>
    rejectAborted(
      new DocumentReaderError(
        "aborted",
        "The PDF open operation was cancelled.",
      ),
    );
  signal.addEventListener("abort", abort, { once: true });
  if (signal.aborted) abort();
  try {
    return await Promise.race([loading.promise, aborted]);
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

async function retryFailedPartialPdfTeardowns(): Promise<void> {
  const failures: unknown[] = [];
  for (const resource of [...failedPartialPdfTeardowns]) {
    try {
      await resource.destroy();
      failedPartialPdfTeardowns.delete(resource);
    } catch (error) {
      failures.push(error);
    }
  }
  if (failures.length > 0) {
    throw new DocumentReaderError(
      "dispose_failed",
      "A previous failed PDF open still owns worker resources.",
      new AggregateError(
        failures,
        "document_reader.partial_pdf_disposal_failed",
      ),
    );
  }
}

async function pdfOutline(
  document: PdfDocument,
): Promise<ReadonlyArray<DocumentReaderOutlineEntry>> {
  const outline = await document.getOutline();
  if (outline === null) return [];
  const entries: DocumentReaderOutlineEntry[] = [];
  const visit = async (items: typeof outline, level: number): Promise<void> => {
    for (const item of items) {
      if (entries.length >= 500) return;
      let pageIndex = 0;
      try {
        const destination =
          typeof item.dest === "string"
            ? await document.getDestination(item.dest)
            : item.dest;
        if (destination !== null && destination !== undefined) {
          pageIndex = await document.getPageIndex(destination[0]);
        }
      } catch {
        pageIndex = 0;
      }
      entries.push({
        anchor: pageAnchor(Math.min(pageIndex, document.numPages - 1)),
        label:
          normalizeDocumentReaderLabel(item.title) ?? `第 ${pageIndex + 1} 页`,
        level: Math.min(level, 6),
      });
      if (item.items.length > 0) await visit(item.items, level + 1);
    }
  };
  await visit(outline, 1);
  return entries;
}

async function openEpub(
  name: string,
  bytes: Uint8Array,
  fingerprint: string,
): Promise<DocumentReaderSession> {
  validateZipDirectoryBudget(bytes);
  const { default: JSZip } = await import("jszip");
  let zip: ZipArchive;
  try {
    zip = await JSZip.loadAsync(bytes, {
      checkCRC32: false,
      createFolders: false,
    });
  } catch (cause) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB archive is invalid.",
      cause,
    );
  }
  const entries = Object.values(zip.files);
  if (entries.length === 0 || entries.length > 4_000) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB entry count exceeds the reader limit.",
    );
  }
  for (const entry of entries) {
    const originalName = entry.unsafeOriginalName ?? entry.name;
    const checkedName = entry.dir
      ? originalName.replace(/\/$/u, "")
      : originalName;
    if (!safeArchivePath(checkedName)) {
      throw new DocumentReaderError(
        "invalid_document",
        "The EPUB contains an unsafe path.",
      );
    }
  }
  const sections = await parseEpubArchive({
    readText: async (path, maximumBytes, budget, signal) => {
      abortIfNeeded(signal);
      const entry = zip.file(path);
      if (entry === null) return null;
      const text = await boundedZipText(entry, maximumBytes, budget);
      abortIfNeeded(signal);
      return text;
    },
  });
  return new SectionDocumentReader(name, fingerprint, "epub", sections);
}

type EpubExtractionBudget = { remainingBytes: number };

type EpubTextArchive = Readonly<{
  readText(
    path: string,
    maximumBytes: number,
    budget: EpubExtractionBudget,
    signal?: AbortSignal,
  ): Promise<string | null>;
}>;

function createRandomAccessEpubArchive(
  archive: RandomAccessZipArchive,
): EpubTextArchive {
  const entries = new Map(
    archive.entries
      .filter((entry) => !entry.directory)
      .map((entry) => [entry.path, entry] as const),
  );
  return Object.freeze({
    readText: async (
      path: string,
      maximumBytes: number,
      budget: EpubExtractionBudget,
      signal?: AbortSignal,
    ): Promise<string | null> => {
      abortIfNeeded(signal);
      const entry = entries.get(path.normalize("NFC"));
      if (entry === undefined) return null;
      const allowedBytes = Math.min(maximumBytes, budget.remainingBytes);
      if (allowedBytes < 1) {
        throw new DocumentReaderError(
          "invalid_document",
          "The EPUB extraction budget is exhausted.",
        );
      }
      if (entry.uncompressedBytes > allowedBytes) {
        throw new DocumentReaderError(
          "invalid_document",
          "An EPUB entry exceeds the extraction limit.",
        );
      }
      const bytes = await archive.readEntry(
        entry.id,
        signal === undefined ? {} : { signal },
      );
      abortIfNeeded(signal);
      if (bytes.byteLength !== entry.uncompressedBytes) {
        throw new DocumentReaderError(
          "invalid_document",
          "An EPUB entry returned an unexpected expanded size.",
        );
      }
      budget.remainingBytes -= bytes.byteLength;
      return decodeText(bytes);
    },
  });
}

async function parseEpubArchive(
  archive: EpubTextArchive,
  signal?: AbortSignal,
): Promise<ReadonlyArray<StoredSection>> {
  const extractionBudget = {
    remainingBytes: EPUB_MAX_EXTRACTED_TEXT_BYTES,
  };
  const mimetype = await archive.readText(
    "mimetype",
    256,
    extractionBudget,
    signal,
  );
  if (mimetype === null || mimetype.trim() !== "application/epub+zip") {
    throw new DocumentReaderError(
      "invalid_document",
      "The archive is not a valid EPUB container.",
    );
  }
  abortIfNeeded(signal);
  if (typeof DOMParser === "undefined") {
    throw new DocumentReaderError(
      "environment_unavailable",
      "EPUB parsing requires the browser document parser.",
    );
  }
  const containerText = await archive.readText(
    "META-INF/container.xml",
    1_048_576,
    extractionBudget,
    signal,
  );
  if (containerText === null) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB container descriptor is missing.",
    );
  }
  const container = parseXml(containerText);
  const packagePath =
    container.querySelector("rootfile")?.getAttribute("full-path") ?? "";
  if (!safeArchivePath(packagePath)) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB package path is invalid.",
    );
  }
  const packageText = await archive.readText(
    packagePath,
    2_097_152,
    extractionBudget,
    signal,
  );
  if (packageText === null) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB package document is missing.",
    );
  }
  const packageDocument = parseXml(packageText);
  const encryptedResources = new Set<string>();
  const encryptionText = await archive.readText(
    "META-INF/encryption.xml",
    1_048_576,
    extractionBudget,
    signal,
  );
  if (encryptionText !== null) {
    const encryptionDocument = parseXml(encryptionText);
    for (const encryptedData of encryptionDocument.getElementsByTagNameNS(
      "*",
      "EncryptedData",
    )) {
      const cipherReference = encryptedData.getElementsByTagNameNS(
        "*",
        "CipherReference",
      )[0];
      const uri = cipherReference?.getAttribute("URI") ?? "";
      if (uri.length === 0) {
        throw new DocumentReaderError(
          "invalid_document",
          "The EPUB encryption descriptor is incomplete.",
        );
      }
      encryptedResources.add(resolveArchivePath("", uri));
    }
  }
  const manifest = new Map<
    string,
    Readonly<{ href: string; mediaType: string }>
  >();
  for (const item of packageDocument.querySelectorAll("manifest > item")) {
    const id = item.getAttribute("id");
    const href = item.getAttribute("href");
    const mediaType = item.getAttribute("media-type");
    if (id !== null && href !== null && mediaType !== null) {
      manifest.set(id, { href, mediaType });
    }
  }
  const base = packagePath.includes("/")
    ? packagePath.slice(0, packagePath.lastIndexOf("/") + 1)
    : "";
  const sections: StoredSection[] = [];
  const retainedBudget = { remainingChars: MARKUP_MAX_RETAINED_CHARS };
  let spineIndex = -1;
  for (const item of packageDocument.querySelectorAll("spine > itemref")) {
    spineIndex += 1;
    abortIfNeeded(signal);
    if (item.getAttribute("linear")?.toLowerCase() === "no") continue;
    const manifestItem = manifest.get(item.getAttribute("idref") ?? "");
    if (
      manifestItem === undefined ||
      !["application/xhtml+xml", "text/html"].includes(
        manifestItem.mediaType.toLowerCase(),
      )
    ) {
      continue;
    }
    const entryPath = resolveArchivePath(base, manifestItem.href);
    if (encryptedResources.has(entryPath)) {
      throw new DocumentReaderError(
        "drm_unsupported",
        "An EPUB spine document is encrypted.",
      );
    }
    const markup = await archive.readText(
      entryPath,
      1_048_576,
      extractionBudget,
      signal,
    );
    if (markup === null) continue;
    const nextSections = await sanitizeMarkupSections(
      null,
      markup,
      true,
      retainedBudget,
    );
    abortIfNeeded(signal);
    if (sections.length + nextSections.length > DOCUMENT_READER_MAX_SECTIONS) {
      throw new DocumentReaderError(
        "invalid_document",
        "The EPUB content exceeds the reader pagination limit.",
      );
    }
    sections.push(...nextSections.map((section, sectionIndex) => ({ ...section,
      textExtraction: { version: 1 as const, coordinateSpace: "unicode_code_points" as const, rangeConvention: "half_open" as const,
        kind: "epub" as const, normalizationVersion: "sanitized-markup-text-v1" as const,
        spineIndex, idref: item.getAttribute("idref")!, href: entryPath, sectionIndex },
    })));
  }
  if (sections.length === 0) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB has no readable spine entries.",
    );
  }
  return sections;
}

function validateZipDirectoryBudget(bytes: Uint8Array): void {
  const minimumEocdBytes = 22;
  const maximumCommentBytes = 65_535;
  const searchStart = Math.max(
    0,
    bytes.byteLength - minimumEocdBytes - maximumCommentBytes,
  );
  let eocdOffset = -1;
  for (
    let offset = bytes.byteLength - minimumEocdBytes;
    offset >= searchStart;
    offset -= 1
  ) {
    if (
      bytes[offset] === 0x50 &&
      bytes[offset + 1] === 0x4b &&
      bytes[offset + 2] === 0x05 &&
      bytes[offset + 3] === 0x06
    ) {
      const view = new DataView(
        bytes.buffer,
        bytes.byteOffset + offset,
        bytes.byteLength - offset,
      );
      const commentBytes = view.getUint16(20, true);
      if (offset + minimumEocdBytes + commentBytes === bytes.byteLength) {
        eocdOffset = offset;
        break;
      }
    }
  }
  if (eocdOffset < 0) throw invalidEpubDirectory();
  const eocd = new DataView(
    bytes.buffer,
    bytes.byteOffset + eocdOffset,
    minimumEocdBytes,
  );
  const diskNumber = eocd.getUint16(4, true);
  const directoryDisk = eocd.getUint16(6, true);
  const diskEntries = eocd.getUint16(8, true);
  const totalEntries = eocd.getUint16(10, true);
  const directoryBytes = eocd.getUint32(12, true);
  const directoryOffset = eocd.getUint32(16, true);
  if (
    diskNumber !== 0 ||
    directoryDisk !== 0 ||
    diskEntries !== totalEntries ||
    totalEntries < 1 ||
    totalEntries > 4_000 ||
    directoryBytes === 0xffffffff ||
    directoryOffset === 0xffffffff ||
    directoryOffset + directoryBytes !== eocdOffset
  ) {
    throw invalidEpubDirectory();
  }
  let offset = directoryOffset;
  let entries = 0;
  while (offset < eocdOffset) {
    if (
      offset + 46 > eocdOffset ||
      bytes[offset] !== 0x50 ||
      bytes[offset + 1] !== 0x4b ||
      bytes[offset + 2] !== 0x01 ||
      bytes[offset + 3] !== 0x02
    ) {
      throw invalidEpubDirectory();
    }
    const header = new DataView(
      bytes.buffer,
      bytes.byteOffset + offset,
      eocdOffset - offset,
    );
    const entryBytes =
      46 +
      header.getUint16(28, true) +
      header.getUint16(30, true) +
      header.getUint16(32, true);
    if (entryBytes < 46 || offset + entryBytes > eocdOffset) {
      throw invalidEpubDirectory();
    }
    entries += 1;
    if (entries > 4_000) throw invalidEpubDirectory();
    offset += entryBytes;
  }
  if (offset !== eocdOffset || entries !== totalEntries) {
    throw invalidEpubDirectory();
  }
}

function invalidEpubDirectory(): DocumentReaderError {
  return new DocumentReaderError(
    "invalid_document",
    "The EPUB central directory is invalid or exceeds the reader limit.",
  );
}

function parseXml(text: string): Document {
  if (/<!DOCTYPE|<!ENTITY/iu.test(text)) {
    throw new DocumentReaderError(
      "invalid_document",
      "External XML declarations are not supported in EPUB documents.",
    );
  }
  const document = new DOMParser().parseFromString(text, "application/xml");
  if (document.querySelector("parsererror") !== null) {
    throw new DocumentReaderError(
      "invalid_document",
      "An EPUB XML document is malformed.",
    );
  }
  return document;
}

async function boundedZipText(
  entry: import("jszip").JSZipObject,
  maximumBytes: number,
  budget: { remainingBytes: number },
): Promise<string> {
  const bytes = await boundedZipBytes(
    entry,
    Math.min(maximumBytes, budget.remainingBytes),
  );
  budget.remainingBytes -= bytes.byteLength;
  return decodeText(bytes);
}

function boundedZipBytes(
  entry: import("jszip").JSZipObject,
  maximumBytes: number,
): Promise<Uint8Array> {
  if (maximumBytes < 1) {
    return Promise.reject(
      new DocumentReaderError(
        "invalid_document",
        "The EPUB extraction budget is exhausted.",
      ),
    );
  }
  return new Promise((resolve, reject) => {
    const chunks: Uint8Array[] = [];
    let totalBytes = 0;
    let settled = false;
    const stream = (
      entry as import("jszip").JSZipObject & {
        internalStream(type: "uint8array"): ZipEntryStream;
      }
    ).internalStream("uint8array");
    const fail = (cause?: unknown) => {
      if (settled) return;
      settled = true;
      stream.pause();
      reject(
        cause instanceof DocumentReaderError
          ? cause
          : new DocumentReaderError(
              "invalid_document",
              "An EPUB entry could not be extracted.",
              cause,
            ),
      );
    };
    stream.on("data", (chunk) => {
      if (settled) return;
      if (chunk.byteLength > maximumBytes - totalBytes) {
        fail(
          new DocumentReaderError(
            "invalid_document",
            "An EPUB entry exceeds the extraction limit.",
          ),
        );
        return;
      }
      chunks.push(chunk);
      totalBytes += chunk.byteLength;
    });
    stream.on("error", fail);
    stream.on("end", () => {
      if (settled) return;
      settled = true;
      const bytes = new Uint8Array(totalBytes);
      let offset = 0;
      for (const chunk of chunks) {
        bytes.set(chunk, offset);
        offset += chunk.byteLength;
      }
      resolve(bytes);
    });
    stream.resume();
  });
}

function safeArchivePath(value: string): boolean {
  return (
    value.length > 0 &&
    value.length <= 512 &&
    hasNoControlCharacters(value) &&
    !value.startsWith("/") &&
    !value.includes("\\") &&
    !value.split("/").some((part) => part === ".." || part.length === 0)
  );
}

function resolveArchivePath(base: string, href: string): string {
  const cleanHref = (href.split("#", 1)[0] ?? "").split("?", 1)[0] ?? "";
  if (cleanHref.startsWith("/")) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB resource path must be relative.",
    );
  }
  const decodedHrefParts = cleanHref.split("/").map((part) => {
    let decoded: string;
    try {
      decoded = decodeURIComponent(part);
    } catch {
      throw new DocumentReaderError(
        "invalid_document",
        "The EPUB resource path has invalid percent encoding.",
      );
    }
    if (decoded.includes("/") || decoded.includes("\\")) {
      throw new DocumentReaderError(
        "invalid_document",
        "The EPUB resource path contains an encoded separator.",
      );
    }
    return decoded;
  });
  const parts = [...base.split("/"), ...decodedHrefParts];
  const resolved: string[] = [];
  for (const part of parts) {
    if (part === "" || part === ".") continue;
    if (part === "..") {
      if (resolved.length === 0) {
        throw new DocumentReaderError(
          "invalid_document",
          "The EPUB spine escapes its package root.",
        );
      }
      resolved.pop();
    } else {
      resolved.push(part);
    }
  }
  const path = resolved.join("/");
  if (!safeArchivePath(path)) {
    throw new DocumentReaderError(
      "invalid_document",
      "The EPUB spine path is invalid.",
    );
  }
  return path;
}

async function searchSections(
  sections: ReadonlyArray<StoredSection>,
  query: string,
  limit: number,
  signal: AbortSignal | undefined,
  anchorKind: "section" | "offset",
  assertUsable: () => void,
): Promise<ReadonlyArray<DocumentReaderSearchResult>> {
  const normalized = checkedSearch(query, limit);
  const results: DocumentReaderSearchResult[] = [];
  for (
    let index = 0;
    index < sections.length && results.length < limit;
    index += 1
  ) {
    if (index > 0 && index % 8 === 0) {
      await yieldToEventLoop();
      assertUsable();
    }
    abortIfNeeded(signal);
    const section = sections[index];
    if (section === undefined) continue;
    appendMatches(
      results,
      section.text,
      normalized,
      limit,
      anchorKind === "section" ? sectionAnchor(index) : offsetAnchor(index),
    );
  }
  return results;
}

function yieldToEventLoop(): Promise<void> {
  return new Promise((resolve) => globalThis.setTimeout(resolve, 0));
}

function startBoundedReaderOperation<T>(
  operations: Set<Promise<unknown>>,
  start: () => Promise<T>,
): Promise<T> {
  if (operations.size >= DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS) {
    return Promise.reject(readerCapacityError());
  }
  let operation: Promise<T>;
  try {
    operation = start();
  } catch (error) {
    return Promise.reject(error);
  }
  operations.add(operation);
  void operation.then(
    () => operations.delete(operation),
    () => operations.delete(operation),
  );
  return operation;
}

function readerCapacityError(): DocumentReaderError {
  return new DocumentReaderError(
    "capacity_reached",
    "The document reader session has reached its concurrency limit.",
  );
}

function appendMatches(
  results: DocumentReaderSearchResult[],
  text: string,
  normalizedQuery: string,
  limit: number,
  anchor: DocumentReaderAnchor,
): void {
  const normalizedText = foldSearchTextWithSourceMap(text);
  let offset = 0;
  while (results.length < limit) {
    const match = normalizedText.value.indexOf(normalizedQuery, offset);
    if (match < 0) return;
    const matchEnd = match + normalizedQuery.length - 1;
    const sourceMatchStart = normalizedText.sourceStarts[match];
    const sourceMatchEnd = normalizedText.sourceEnds[matchEnd];
    if (sourceMatchStart === undefined || sourceMatchEnd === undefined) return;
    const excerptStart = safeUtf16Start(
      text,
      Math.max(0, sourceMatchStart - 48),
    );
    const excerptEnd = safeUtf16End(text, excerptStart, sourceMatchEnd + 72);
    results.push({
      anchor,
      excerpt: text.slice(excerptStart, excerptEnd),
      matchStart: sourceMatchStart - excerptStart,
      matchLength: sourceMatchEnd - sourceMatchStart,
    });
    offset = match + Math.max(normalizedQuery.length, 1);
  }
}

function checkedSearch(query: string, limit: number): string {
  const rawLength = Array.from(query).length;
  const normalized = foldSearchText(query.trim());
  if (
    rawLength > 128 ||
    normalized.length === 0 ||
    Array.from(normalized).length > 128 ||
    !Number.isSafeInteger(limit) ||
    limit < 1 ||
    limit > DOCUMENT_READER_MAX_SEARCH_RESULTS
  ) {
    throw new DocumentReaderError(
      "invalid_document",
      "Search input exceeds the reader limits.",
    );
  }
  return normalized;
}

function foldSearchText(value: string): string {
  return Array.from(value, (character) => character.toLocaleLowerCase()).join(
    "",
  );
}

function foldSearchTextWithSourceMap(value: string): Readonly<{
  value: string;
  sourceStarts: ReadonlyArray<number>;
  sourceEnds: ReadonlyArray<number>;
}> {
  const folded: string[] = [];
  const sourceStarts: number[] = [];
  const sourceEnds: number[] = [];
  let sourceOffset = 0;
  for (const character of value) {
    const next = character.toLocaleLowerCase();
    folded.push(next);
    for (let index = 0; index < next.length; index += 1) {
      sourceStarts.push(sourceOffset);
      sourceEnds.push(sourceOffset + character.length);
    }
    sourceOffset += character.length;
  }
  return { value: folded.join(""), sourceStarts, sourceEnds };
}

function abortIfNeeded(signal?: AbortSignal): void {
  if (signal?.aborted === true) {
    throw new DocumentReaderError("aborted", "Document search was cancelled.");
  }
}

function linkAbortSignals(
  primary: AbortSignal,
  secondary: AbortSignal | undefined,
): Readonly<{ signal: AbortSignal; release(): void }> {
  const controller = new AbortController();
  const abortFromPrimary = () => {
    if (!controller.signal.aborted) controller.abort(primary.reason);
  };
  const abortFromSecondary = () => {
    if (!controller.signal.aborted) controller.abort(secondary?.reason);
  };
  primary.addEventListener("abort", abortFromPrimary, { once: true });
  secondary?.addEventListener("abort", abortFromSecondary, { once: true });
  if (primary.aborted) abortFromPrimary();
  if (secondary?.aborted === true) abortFromSecondary();
  return Object.freeze({
    signal: controller.signal,
    release: () => {
      primary.removeEventListener("abort", abortFromPrimary);
      secondary?.removeEventListener("abort", abortFromSecondary);
    },
  });
}

function checkedAnchor(
  anchor: DocumentReaderAnchor,
  kind: DocumentReaderAnchor["kind"],
  count: number,
): number {
  if (
    anchor.version !== 1 ||
    anchor.kind !== kind ||
    !Number.isSafeInteger(anchor.index) ||
    anchor.index < 0 ||
    anchor.index >= count
  ) {
    throw invalidAnchor();
  }
  return anchor.index;
}

function invalidAnchor(): DocumentReaderError {
  return new DocumentReaderError(
    "invalid_anchor",
    "The document position is no longer valid.",
  );
}

export function pageAnchor(index: number): DocumentReaderAnchor {
  return { version: 1, kind: "page", index };
}

export function sectionAnchor(index: number): DocumentReaderAnchor {
  return { version: 1, kind: "section", index };
}

export function offsetAnchor(index: number): DocumentReaderAnchor {
  return { version: 1, kind: "offset", index };
}

export function normalizeDocumentReaderLabel(value: string): string | null {
  const normalized = value.replace(/\s+/gu, " ").trim();
  const bounded = Array.from(normalized).slice(0, 160).join("");
  return bounded.length > 0 ? bounded : null;
}

function safeUtf16End(
  value: string,
  start: number,
  proposedEnd: number,
): number {
  let end = Math.min(value.length, proposedEnd);
  if (
    end > start &&
    end < value.length &&
    isHighSurrogate(value.charCodeAt(end - 1)) &&
    isLowSurrogate(value.charCodeAt(end))
  ) {
    end -= 1;
  }
  return end;
}

function safeUtf16Start(value: string, proposedStart: number): number {
  let start = Math.max(0, Math.min(value.length, proposedStart));
  if (
    start > 0 &&
    start < value.length &&
    isHighSurrogate(value.charCodeAt(start - 1)) &&
    isLowSurrogate(value.charCodeAt(start))
  ) {
    start -= 1;
  }
  return start;
}

function isHighSurrogate(value: number): boolean {
  return value >= 0xd800 && value <= 0xdbff;
}

function isLowSurrogate(value: number): boolean {
  return value >= 0xdc00 && value <= 0xdfff;
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function startsWith(bytes: Uint8Array, prefix: ReadonlyArray<number>): boolean {
  return prefix.every((value, index) => bytes[index] === value);
}

import type JSZip from "jszip";
