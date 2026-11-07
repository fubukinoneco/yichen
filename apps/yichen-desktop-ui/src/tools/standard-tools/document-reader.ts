import {
  createDocumentReaderProtocolAdapter,
  DocumentReaderPageRenderer,
  documentReaderPickerExtensions,
  documentReaderSourceLimitForName,
  listDocumentReaderFormats,
  openDocumentReader,
  openDocumentReaderSource,
  openDocumentReaderSourceTracked,
  openDocumentReaderTracked,
  selectDocumentReaderFormats,
} from "../document-reader/index.js";
import type { StandardDocumentReaderTool } from "./types.js";

export const standardDocumentReaderTool: StandardDocumentReaderTool =
  Object.freeze({
    kind: "document_reader",
    packageId: "yichen.document_reader",
    toolIds: Object.freeze(["yichen.document_reader.session"]),
    version: "0.1.0",
    featureSlices: Object.freeze([
      "reader.lifecycle",
      "reader.open",
      "reader.render",
      "reader.search",
    ]),
    createProtocol: createDocumentReaderProtocolAdapter,
    formats: listDocumentReaderFormats,
    open: openDocumentReader,
    openSource: openDocumentReaderSource,
    openSourceTracked: openDocumentReaderSourceTracked,
    openTracked: openDocumentReaderTracked,
    pickerExtensions: documentReaderPickerExtensions,
    sourceLimitForName: documentReaderSourceLimitForName,
    renderer: DocumentReaderPageRenderer,
    selectFormats: selectDocumentReaderFormats,
  });

export function requireStandardDocumentReaderTool(): StandardDocumentReaderTool {
  return standardDocumentReaderTool;
}

export type { StandardDocumentReaderTool } from "./types.js";
