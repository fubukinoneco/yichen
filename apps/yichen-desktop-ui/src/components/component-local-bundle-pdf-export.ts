import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import {
  receiveBoundedRpcBytes,
  sendBoundedRpcBytes,
  type BoundedRpcBytes,
} from "../tools/component-user-data/bounded-rpc-transfer.js";
import { DocumentIoError } from "../tools/document-io/document-io.js";
import {
  PDF_EXPORT_MAX_BYTES, PDF_EXPORT_MAX_PAGES,
  type DocumentPdfPageInput, type DocumentPdfExportOptions, type DocumentPdfExportResult,
} from "../tools/document-io/pdf-page-contract.js";
export { PDF_EXPORT_MAX_BYTES, PDF_EXPORT_MAX_PAGES } from "../tools/document-io/pdf-page-contract.js";
export type { DocumentPdfPageInput, DocumentPdfExportOptions, DocumentPdfExportResult } from "../tools/document-io/pdf-page-contract.js";

type ComponentScope = Readonly<{ component_id: string; instance_id: string }>;
type PdfResult = Omit<DocumentPdfExportResult, "bytes"> & Readonly<{ bytes: BoundedRpcBytes }>;
let bound: Readonly<{ scope: ComponentScope; rpc: ReturnType<typeof createComponentAuthorRpc> }> | undefined;
const fail = (code: string) => Object.assign(new Error(code), { code });
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const invalid = (message: string) => new DocumentIoError("invalid_document", message, { recoverable: true });
const unavailable = () => new DocumentIoError("environment_unavailable", "PDF export requires a bound local component standard tool.", { recoverable: true });

/** Fixed local bootstrap only; the host independently captures identity and authorizes the original sink. */
export function bindLocalComponentPdfExport(
  scope: Readonly<{ componentId: string; instanceId: string }>,
  rpc: ReturnType<typeof createComponentAuthorRpc>,
): void {
  if (bound !== undefined) throw fail("component.local_bundle.pdf_export_already_bound");
  bound = Object.freeze({ scope: Object.freeze({ component_id: scope.componentId, instance_id: scope.instanceId }), rpc });
}

/** A raw realm never receives the main window's unscoped converter authority. */
export async function exportPdfPages(
  _pages: readonly DocumentPdfPageInput[],
  options: DocumentPdfExportOptions = {},
): Promise<DocumentPdfExportResult> {
  assertNotAborted(options.signal);
  throw unavailable();
}

export async function exportComponentPdfPages(
  pages: readonly DocumentPdfPageInput[],
  componentScope: ComponentScope,
  options: DocumentPdfExportOptions = {},
): Promise<DocumentPdfExportResult> {
  const signal = options.signal;
  assertNotAborted(signal);
  const binding = bound;
  if (binding === undefined) throw unavailable();
  if (!binding.rpc.isCurrent()) throw fail("component.port_retired");
  if (componentScope.component_id !== binding.scope.component_id || componentScope.instance_id !== binding.scope.instance_id)
    throw fail("component.port_scope_invalid");
  if (!Array.isArray(pages) || pages.length === 0) throw invalid("PDF export requires at least one PNG page.");
  if (pages.length > PDF_EXPORT_MAX_PAGES)
    throw new DocumentIoError("file_too_large", "PDF export exceeds the 256-page limit.", { recoverable: true });
  let size = 0;
  const captured = pages.map(page => {
    if (!page || typeof page !== "object" || !(page.pngBytes instanceof Uint8Array)
      || !Number.isFinite(page.widthPoints) || !Number.isFinite(page.heightPoints)) throw invalid("PDF page bytes or physical dimensions are invalid.");
    size += page.pngBytes.byteLength;
    if (size > PDF_EXPORT_MAX_BYTES)
      throw new DocumentIoError("file_too_large", "PDF page PNG data exceeds the 32 MiB limit.", { recoverable: true });
    return { pngBytes: page.pngBytes, widthPoints: page.widthPoints, heightPoints: page.heightPoints };
  });
  const body = new Uint8Array(size);
  let offset = 0;
  const table = captured.map(page => {
    body.set(page.pngBytes, offset); offset += page.pngBytes.byteLength;
    return { byte_length: page.pngBytes.byteLength, width_points: page.widthPoints, height_points: page.heightPoints };
  });
  const rpc = binding.rpc;
  let stageRef: string | undefined;
  let resultRef: string | undefined;
  try {
    assertNotAborted(signal);
    const result = await sendBoundedRpcBytes<PdfResult>(body, PDF_EXPORT_MAX_BYTES, {
      begin: async input => {
        const stage = await rpc.call<{ stage_ref: string; next_offset: number }>("pdfExportBegin", { ...input, pages: table });
        stageRef = stage.stage_ref; return stage;
      },
      append: (stage, position, bytes) => rpc.call("pdfExportChunk", { stage_ref: stage, offset: position, bytes }),
      commit: stage => rpc.call("pdfExportCommit", { stage_ref: stage }),
      release: async stage => { await rpc.call("pdfExportRelease", { stage_ref: stage }); stageRef = undefined; },
    });
    if (!record(result) || result.format !== "pdf" || result.mimeType !== "application/pdf" || result.fileExtension !== "pdf"
      || result.pageCount !== captured.length || !record(result.bytes)) throw invalidResult();
    if (typeof result.bytes.result_ref === "string") resultRef = result.bytes.result_ref;
    const bytes = await receiveBoundedRpcBytes(result.bytes as BoundedRpcBytes, PDF_EXPORT_MAX_BYTES,
      (reference, position) => rpc.call("pdfExportResultRead", { result_ref: reference, offset: position }),
      async reference => { await rpc.call("pdfExportResultRelease", { result_ref: reference }); resultRef = undefined; });
    if (![37, 80, 68, 70, 45].every((byte, index) => bytes[index] === byte)) throw invalidResult();
    assertNotAborted(signal);
    return { format: "pdf", bytes, mimeType: "application/pdf", fileExtension: "pdf", pageCount: captured.length };
  } catch (cause) {
    if (stageRef !== undefined) await rpc.call("pdfExportRelease", { stage_ref: stageRef }).catch(() => undefined);
    if (resultRef !== undefined) await rpc.call("pdfExportResultRelease", { result_ref: resultRef }).catch(() => undefined);
    assertNotAborted(signal);
    throw cause;
  }
}

function invalidResult(): DocumentIoError {
  return new DocumentIoError("conversion_failed", "The PDF exporter returned an invalid byte result.", { recoverable: true });
}

function assertNotAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted) throw new DocumentIoError("aborted", "PDF export was cancelled.", { recoverable: true, cause: signal.reason });
}
