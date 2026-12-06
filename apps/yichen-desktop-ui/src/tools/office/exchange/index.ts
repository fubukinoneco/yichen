import type {
  NativeWorkbookDocument,
  OfficeExportResult,
  OfficeImportResult,
} from "../contracts/index.js";
import type { ExchangeOptions } from "./common.js";
import { runOfficeConversion as convert } from "./worker-client.js";

export type OfficeSourceDetectionOptions = ExchangeOptions &
  Readonly<{ mimeType?: string }>;

export function detectOfficeSourceFormat(
  name: string,
  bytes: Uint8Array,
  options: OfficeSourceDetectionOptions = {},
): Promise<DocumentDetection> {
  return convert<DocumentDetection>(
    {
      action: "detect",
      name,
      bytes,
      ...(options.mimeType ? { mimeType: options.mimeType } : {}),
    },
    options,
  );
}

export type { DocumentDetection } from "../../document-capabilities/document-capabilities.js";
export function importXlsx(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
) {
  return convert<OfficeImportResult>(
    { action: "import-xlsx", name, bytes: bytes.slice() },
    options,
  );
}
export function importPptx(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
) {
  return convert<OfficeImportResult>(
    { action: "import-pptx", name, bytes: bytes.slice() },
    options,
  );
}
export function exportXlsx(
  document: NativeWorkbookDocument,
  options: ExchangeOptions = {},
) {
  return convert<OfficeExportResult>(
    {
      action: "export-xlsx",
      document,
      ...(options.consent ? { consent: options.consent } : {}),
    },
    options,
  );
}
export { exportPptx } from "./pptx-export-client.js";
export type { ExchangeOptions } from "./common.js";
export {
  EXCHANGE_LIMITS,
  getWriteBackEligibility,
  OFFICE_SOURCE_DETECTION_MAX_BYTES,
  OfficeExchangeError,
} from "./common.js";
export {
  DOCX_MAX_HTML_BYTES,
  DOCX_PROFILE,
  exportDocxCopy,
  importDocx,
  inspectDocxDocument,
} from "./docx.js";
export { inspectPptxExport, PPTX_PROFILE } from "./pptx.js";
export { inspectXlsxExport, XLSX_PROFILE } from "./xlsx.js";
export const loadExchangePanel = () => import("./ExchangePanel.js");
export const createPagedDocumentFromOfficeText: typeof import("./paged-document.js").createPagedDocumentFromOfficeText =
  (...args) =>
    import("./paged-document.js").then((module) =>
      module.createPagedDocumentFromOfficeText(...args),
    );
export type {
  OfficePagedImportOptions,
  OfficePagedImportResult,
} from "./paged-document.js";

import type { DocumentDetection } from "../../document-capabilities/document-capabilities.js";
