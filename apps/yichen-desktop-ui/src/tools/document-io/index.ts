export type {
  DocumentExportFormat,
  DocumentExportResult,
  DocumentFidelity,
  DocumentImportInput,
  DocumentIoErrorCode,
  DocumentIoOptions,
  DocumentIoWarning,
  DocumentSourceFormat,
  DocumentTextExportFormat,
  SafeRichDocument,
} from "./document-io.js";
export { exportDocx, type DocxExportResult } from "./native-document-export.js";
export {
  exportPdfPages,
  PDF_EXPORT_MAX_BYTES,
  PDF_EXPORT_MAX_PAGES,
  type DocumentPdfExportOptions,
  type DocumentPdfExportResult,
  type DocumentPdfPageInput,
} from "./pdf-page-export.js";
export {
  exportNativeDocument,
  inspectNativeExport,
  type NativeDocumentExportResult,
  type NativeExportFormat,
  type NativeExportLoss,
  type NativeExportPlan,
} from "./native-export-plan.js";
export {
  DocumentIoError,
  documentIoContractVersion,
  documentIoMaxInputBytes,
  exportDocument,
  exportRichDocument,
  importDocumentBytes,
  importDocumentFile,
} from "./document-io.js";
