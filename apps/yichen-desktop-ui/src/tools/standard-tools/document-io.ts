import {
  exportDocument,
  exportRichDocument,
  exportDocx,
  exportNativeDocument,
  exportPdfPages,
  inspectNativeExport,
  importDocumentBytes,
  importDocumentFile,
} from "../document-io/index.js";
import type { StandardDocumentIoTool } from "./types.js";

export const standardDocumentIoTool: StandardDocumentIoTool = Object.freeze({
  kind: "document_converter",
  packageId: "yichen.document_io",
  toolIds: Object.freeze(["yichen.document_io.convert"]),
  version: "0.2.0",
  featureSlices: Object.freeze(["document.export", "document.import"]),
  importBytes: importDocumentBytes,
  importFile: importDocumentFile,
  exportDocument,
  exportTextDocument: exportRichDocument,
  exportDocx,
  exportNativeDocument,
  exportPdfPages,
  inspectNativeExport,
});

export function requireStandardDocumentIoTool(): StandardDocumentIoTool {
  return standardDocumentIoTool;
}

export type { StandardDocumentIoTool } from "./types.js";
