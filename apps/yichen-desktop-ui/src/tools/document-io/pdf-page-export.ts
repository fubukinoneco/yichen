import { invokeDesktopCommand } from "../../platform/ipc-client.js";
import {
  DocumentIoError,
  documentIoContractVersion,
} from "./document-io.js";
import {
  PDF_EXPORT_MAX_PAGES, PDF_EXPORT_MAX_BYTES,
  type DocumentPdfPageInput, type DocumentPdfExportOptions, type DocumentPdfExportResult,
} from "./pdf-page-contract.js";
export { PDF_EXPORT_MAX_PAGES, PDF_EXPORT_MAX_BYTES } from "./pdf-page-contract.js";
export type { DocumentPdfPageInput, DocumentPdfExportOptions, DocumentPdfExportResult } from "./pdf-page-contract.js";

const MAX_PAGE_PIXELS = 16_000_000;
const MAX_TOTAL_PIXELS = 128_000_000;
const MAX_PAGE_POINTS = 14_400;
const BASE64_ALPHABET =
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

type ComponentScope = Readonly<{
  component_id: string;
  instance_id: string;
}>;

type PdfPagePayload = Readonly<{
  png_base64: string;
  width_points: number;
  height_points: number;
}>;

type PdfExportRequest = Readonly<{
  contract_version: typeof documentIoContractVersion;
  pages: readonly PdfPagePayload[];
  component_scope?: ComponentScope;
}>;

export function exportPdfPages(
  pages: readonly DocumentPdfPageInput[],
  options: DocumentPdfExportOptions = {},
): Promise<DocumentPdfExportResult> {
  return exportPdfPagesWithScope(pages, options);
}

/** Host-only entry; the component facade supplies its bound runtime identity. */
export function exportComponentPdfPages(
  pages: readonly DocumentPdfPageInput[],
  componentScope: ComponentScope,
  options: DocumentPdfExportOptions = {},
): Promise<DocumentPdfExportResult> {
  return exportPdfPagesWithScope(pages, options, componentScope);
}

async function exportPdfPagesWithScope(
  pages: readonly DocumentPdfPageInput[],
  options: DocumentPdfExportOptions,
  componentScope?: ComponentScope,
): Promise<DocumentPdfExportResult> {
  const signal = options.signal;
  assertNotAborted(signal);
  const validated = validatePages(pages);
  const payload: PdfExportRequest = {
    contract_version: documentIoContractVersion,
    pages: validated.map(({ pngBytes, widthPoints, heightPoints }) => ({
      png_base64: encodeBase64(pngBytes),
      width_points: widthPoints,
      height_points: heightPoints,
    })),
    ...(componentScope === undefined
      ? {}
      : {
          component_scope: {
            component_id: componentScope.component_id,
            instance_id: componentScope.instance_id,
          },
        }),
  };
  assertNotAborted(signal);
  let response: unknown;
  try {
    response = await invokeDesktopCommand<PdfExportRequest, unknown>(
      "document_io_export_pdf_pages",
      "document_io.export_pdf_pages",
      payload,
    );
  } catch (cause) {
    assertNotAborted(signal);
    throw cause;
  }
  // Aborting discards the result; the native worker has its own lifetime limit.
  assertNotAborted(signal);
  return decodeExportResponse(response, validated.length);
}

function validatePages(
  pages: readonly DocumentPdfPageInput[],
): DocumentPdfPageInput[] {
  if (!Array.isArray(pages) || pages.length === 0) {
    throw invalidDocument("PDF export requires at least one PNG page.");
  }
  if (pages.length > PDF_EXPORT_MAX_PAGES) {
    throw limitExceeded("PDF export exceeds the 256-page limit.");
  }
  const pageCount = pages.length;
  const validated: DocumentPdfPageInput[] = [];
  let totalBytes = 0;
  let totalPixels = 0;
  for (let index = 0; index < pageCount; index += 1) {
    const page = pages[index];
    if (page === null || typeof page !== "object") {
      throw invalidDocument("PDF export contains an invalid page.");
    }
    const { pngBytes, widthPoints, heightPoints } = page;
    if (
      !isPagePoints(widthPoints) ||
      !isPagePoints(heightPoints) ||
      !(pngBytes instanceof Uint8Array)
    ) {
      throw invalidDocument("PDF page bytes or physical dimensions are invalid.");
    }
    totalBytes += pngBytes.byteLength;
    if (totalBytes > PDF_EXPORT_MAX_BYTES) {
      throw limitExceeded("PDF page PNG data exceeds the 32 MiB limit.");
    }
    const pixels = pngPixels(pngBytes);
    totalPixels += pixels;
    if (pixels > MAX_PAGE_PIXELS || totalPixels > MAX_TOTAL_PIXELS) {
      throw limitExceeded("PDF page PNG data exceeds the pixel budget.");
    }
    validated.push({ pngBytes, widthPoints, heightPoints });
  }
  return validated;
}

function isPagePoints(value: number): boolean {
  return Number.isFinite(value) && value > 0 && value <= MAX_PAGE_POINTS;
}

function pngPixels(bytes: Uint8Array): number {
  const signature = [137, 80, 78, 71, 13, 10, 26, 10];
  if (
    bytes.byteLength < 33 ||
    !signature.every((byte, index) => bytes[index] === byte)
  ) {
    throw invalidDocument("PDF pages must contain PNG bytes.");
  }
  const header = new DataView(bytes.buffer, bytes.byteOffset, 24);
  if (
    header.getUint32(8) !== 13 ||
    header.getUint32(12) !== 0x49484452
  ) {
    throw invalidDocument("PDF page PNG has an invalid IHDR header.");
  }
  const width = header.getUint32(16);
  const height = header.getUint32(20);
  if (width === 0 || height === 0) {
    throw invalidDocument("PDF page PNG dimensions must be positive.");
  }
  return width * height;
}

function encodeBase64(bytes: Uint8Array): string {
  const chunks: string[] = [];
  // A multiple of three avoids padding between bounded encoding chunks.
  const chunkBytes = 24_576;
  for (let offset = 0; offset < bytes.byteLength; offset += chunkBytes) {
    chunks.push(
      globalThis.btoa(
        String.fromCharCode(...bytes.subarray(offset, offset + chunkBytes)),
      ),
    );
  }
  return chunks.join("");
}

function decodeExportResponse(
  response: unknown,
  expectedPageCount: number,
): DocumentPdfExportResult {
  if (
    response === null ||
    typeof response !== "object" ||
    !("contract_version" in response) ||
    response.contract_version !== documentIoContractVersion ||
    !("page_count" in response) ||
    response.page_count !== expectedPageCount ||
    !("byte_length" in response) ||
    typeof response.byte_length !== "number" ||
    !Number.isSafeInteger(response.byte_length) ||
    response.byte_length < 1 ||
    response.byte_length > PDF_EXPORT_MAX_BYTES ||
    !("pdf_base64" in response) ||
    typeof response.pdf_base64 !== "string"
  ) {
    throw invalidResponse();
  }
  const { pdf_base64: encoded, byte_length: byteLength } = response;
  const padding = encoded.endsWith("==") ? 2 : encoded.endsWith("=") ? 1 : 0;
  if (
    encoded.length !== Math.ceil(byteLength / 3) * 4 ||
    !/^[A-Za-z0-9+/]*={0,2}$/u.test(encoded) ||
    padding !== (3 - (byteLength % 3)) % 3 ||
    (padding === 2 &&
      (BASE64_ALPHABET.indexOf(encoded.at(-3) ?? "") & 15) !== 0) ||
    (padding === 1 &&
      (BASE64_ALPHABET.indexOf(encoded.at(-2) ?? "") & 3) !== 0)
  ) {
    throw invalidResponse();
  }
  let decoded: string;
  try {
    decoded = globalThis.atob(encoded);
  } catch (cause) {
    throw invalidResponse(cause);
  }
  if (decoded.length !== byteLength || !decoded.startsWith("%PDF-")) {
    throw invalidResponse();
  }
  return {
    format: "pdf",
    bytes: Uint8Array.from(decoded, (character) => character.charCodeAt(0)),
    mimeType: "application/pdf",
    fileExtension: "pdf",
    pageCount: expectedPageCount,
  };
}

function invalidDocument(message: string): DocumentIoError {
  return new DocumentIoError("invalid_document", message, { recoverable: true });
}

function limitExceeded(message: string): DocumentIoError {
  return new DocumentIoError("file_too_large", message, { recoverable: true });
}

function invalidResponse(cause?: unknown): DocumentIoError {
  return new DocumentIoError(
    "conversion_failed",
    "The PDF exporter returned an invalid byte result.",
    { recoverable: true, cause },
  );
}

function assertNotAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted) {
    throw new DocumentIoError("aborted", "PDF export was cancelled.", {
      recoverable: true,
      cause: signal.reason,
    });
  }
}
