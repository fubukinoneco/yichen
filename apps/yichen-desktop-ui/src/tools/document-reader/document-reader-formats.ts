export const DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES = 33_554_432;
export const DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES = 500 * 1024 * 1024 - 1;

export type DocumentReaderFormat =
  | "plain_text"
  | "markdown"
  | "html"
  | "fb2"
  | "pdf"
  | "epub"
  | "docx"
  | "xlsx"
  | "wps_ooxml"
  | "legacy_doc"
  | "legacy_wps"
  | "mobi"
  | "image"
  | "image_archive";

export type DocumentReaderFormatDescriptor = Readonly<{
  id: DocumentReaderFormat;
  extensions: ReadonlyArray<string>;
  mimeTypes: ReadonlyArray<string>;
  sourceKind: "single" | "archive";
  renderKind: "text" | "fixed" | "image";
  openCost: "light" | "heavy";
  maxSourceBytes: number;
}>;

const DEFAULT_LIMIT = DOCUMENT_READER_DEFAULT_MAX_SOURCE_BYTES;
const LARGE_LIMIT = DOCUMENT_READER_LARGE_MAX_SOURCE_BYTES;

export const DOCUMENT_READER_FORMATS: ReadonlyArray<DocumentReaderFormatDescriptor> =
  Object.freeze([
    descriptor(
      "plain_text",
      ["log", "text", "txt"],
      ["text/plain"],
      "single",
      "text",
      "light",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "markdown",
      ["markdown", "md"],
      ["text/markdown"],
      "single",
      "text",
      "light",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "html",
      ["htm", "html"],
      ["text/html"],
      "single",
      "text",
      "light",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "fb2",
      ["fb2"],
      ["application/x-fictionbook+xml"],
      "single",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "pdf",
      ["pdf"],
      ["application/pdf"],
      "single",
      "fixed",
      "heavy",
      LARGE_LIMIT,
    ),
    descriptor(
      "epub",
      ["epub"],
      ["application/epub+zip"],
      "archive",
      "text",
      "heavy",
      LARGE_LIMIT,
    ),
    descriptor(
      "docx",
      ["docm", "docx", "dotx"],
      [
        "application/vnd.ms-word.document.macroenabled.12",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
      ],
      "archive",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "xlsx",
      ["xlsx"],
      ["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
      "archive",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "wps_ooxml",
      ["wps"],
      [],
      "archive",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "legacy_doc",
      ["doc"],
      ["application/msword"],
      "single",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "legacy_wps",
      ["wps"],
      ["application/vnd.ms-works"],
      "single",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "mobi",
      ["azw", "azw3", "mobi", "prc"],
      ["application/x-mobipocket-ebook"],
      "single",
      "text",
      "heavy",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "image",
      ["apng", "avif", "bmp", "gif", "ico", "jpeg", "jpg", "png", "webp"],
      [
        "image/apng",
        "image/avif",
        "image/bmp",
        "image/gif",
        "image/jpeg",
        "image/png",
        "image/vnd.microsoft.icon",
        "image/webp",
      ],
      "single",
      "image",
      "light",
      DEFAULT_LIMIT,
    ),
    descriptor(
      "image_archive",
      ["cbz", "zip"],
      ["application/vnd.comicbook+zip", "application/zip"],
      "archive",
      "image",
      "heavy",
      LARGE_LIMIT,
    ),
  ]);

const descriptorById = new Map(
  DOCUMENT_READER_FORMATS.map((format) => [format.id, format] as const),
);

export function listDocumentReaderFormats(): ReadonlyArray<DocumentReaderFormatDescriptor> {
  return DOCUMENT_READER_FORMATS;
}

export function selectDocumentReaderFormats(
  ids?: ReadonlyArray<DocumentReaderFormat>,
): ReadonlySet<DocumentReaderFormat> {
  if (ids === undefined) return new Set(descriptorById.keys());
  const selected = new Set<DocumentReaderFormat>();
  for (const id of ids) {
    if (!descriptorById.has(id)) {
      throw new Error("document_reader.format_selection_invalid");
    }
    selected.add(id);
  }
  return selected;
}

export function documentReaderFormatDescriptor(
  format: DocumentReaderFormat,
): DocumentReaderFormatDescriptor {
  const found = descriptorById.get(format);
  if (found === undefined) {
    throw new Error("document_reader.format_unknown");
  }
  return found;
}

export function documentReaderPickerExtensions(
  allowedFormats?: ReadonlySet<DocumentReaderFormat>,
): ReadonlyArray<string> {
  const extensions = new Set<string>();
  for (const format of DOCUMENT_READER_FORMATS) {
    if (allowedFormats !== undefined && !allowedFormats.has(format.id))
      continue;
    for (const extension of format.extensions) extensions.add(extension);
  }
  return [...extensions].sort();
}

export function documentReaderSourceLimitForName(sourceName: string): number {
  const extension = sourceExtension(sourceName);
  let limit = DEFAULT_LIMIT;
  for (const format of DOCUMENT_READER_FORMATS) {
    if (format.extensions.includes(extension)) {
      limit = Math.max(limit, format.maxSourceBytes);
    }
  }
  return limit;
}

export function detectDocumentReaderFormat(
  sourceName: string,
  mimeType: string,
  bytes: Uint8Array,
): DocumentReaderFormat {
  const extension = sourceExtension(sourceName);
  const normalizedMime = mimeType.toLowerCase().split(";", 1)[0]?.trim() ?? "";

  if (startsWith(bytes, [0x25, 0x50, 0x44, 0x46, 0x2d])) return "pdf";
  if (isImageSignature(bytes)) return "image";
  if (isMobiSignature(bytes)) return "mobi";
  if (startsWith(bytes, [0xd0, 0xcf, 0x11, 0xe0])) {
    return extension === "wps" ? "legacy_wps" : "legacy_doc";
  }
  if (startsWith(bytes, [0x50, 0x4b, 0x03, 0x04]) || startsWith(bytes, [0x50, 0x4b, 0x05, 0x06])) {
    if (extension === "epub") return "epub";
    if (["docm", "docx", "dotx"].includes(extension)) return "docx";
    if (extension === "xlsx") return "xlsx";
    if (extension === "wps") return "wps_ooxml";
    if (["cbz", "zip"].includes(extension)) return "image_archive";
  }

  for (const format of DOCUMENT_READER_FORMATS) {
    // Browser image decoding is content-gated so excluded HEIC/RAW/SVG data
    // cannot be smuggled in under a supported filename or MIME type.
    if (!["plain_text", "markdown", "html", "fb2"].includes(format.id)) continue;
    if (
      format.extensions.includes(extension) ||
      format.mimeTypes.includes(normalizedMime)
    ) {
      return format.id;
    }
  }
  throw new Error("document_reader.unsupported_format");
}

function descriptor(
  id: DocumentReaderFormat,
  extensions: ReadonlyArray<string>,
  mimeTypes: ReadonlyArray<string>,
  sourceKind: DocumentReaderFormatDescriptor["sourceKind"],
  renderKind: DocumentReaderFormatDescriptor["renderKind"],
  openCost: DocumentReaderFormatDescriptor["openCost"],
  maxSourceBytes: number,
): DocumentReaderFormatDescriptor {
  return Object.freeze({
    id,
    extensions: Object.freeze([...extensions]),
    mimeTypes: Object.freeze([...mimeTypes]),
    sourceKind,
    renderKind,
    openCost,
    maxSourceBytes,
  });
}

function sourceExtension(sourceName: string): string {
  return sourceName.toLowerCase().split(".").pop() ?? "";
}

function startsWith(bytes: Uint8Array, prefix: ReadonlyArray<number>): boolean {
  return prefix.every((value, index) => bytes[index] === value);
}

function isMobiSignature(bytes: Uint8Array): boolean {
  if (bytes.byteLength < 68) return false;
  return new TextDecoder("ascii").decode(bytes.subarray(60, 68)) === "BOOKMOBI";
}

function isImageSignature(bytes: Uint8Array): boolean {
  return (
    startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) ||
    startsWith(bytes, [0xff, 0xd8, 0xff]) ||
    startsWith(bytes, [0x47, 0x49, 0x46, 0x38]) ||
    startsWith(bytes, [0x42, 0x4d]) ||
    startsWith(bytes, [0x00, 0x00, 0x01, 0x00]) ||
    (startsWith(bytes, [0x52, 0x49, 0x46, 0x46]) &&
      new TextDecoder("ascii").decode(bytes.subarray(8, 12)) === "WEBP") ||
    isAvifSignature(bytes)
  );
}

function isAvifSignature(bytes: Uint8Array): boolean {
  if (
    bytes.byteLength < 12 ||
    new TextDecoder("ascii").decode(bytes.subarray(4, 8)) !== "ftyp"
  ) {
    return false;
  }
  const decoder = new TextDecoder("ascii");
  if (/^avi[fs]$/u.test(decoder.decode(bytes.subarray(8, 12)))) return true;
  for (
    let offset = 16;
    offset + 4 <= Math.min(bytes.byteLength, 64);
    offset += 4
  ) {
    if (/^avi[fs]$/u.test(decoder.decode(bytes.subarray(offset, offset + 4)))) {
      return true;
    }
  }
  return false;
}
