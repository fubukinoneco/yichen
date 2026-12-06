export {
  decodeNative,
  decodeNativeSnapshot,
  encodeNative,
  encodeNativeSnapshot,
  getFullSnapshot,
  importExperimentalSnapshot,
  inspectExperimentalSnapshot,
  validateNativeSnapshot,
  snapshotLimits,
  SnapshotRevisionError,
  SnapshotValidationError,
  type ExperimentalImportReport,
} from "./document-model.js";
export type {
  NativeSnapshot,
  NotebookAsset,
  NotebookDocument,
} from "./contracts.js";

export const nativeNotebookFormat = Object.freeze({
  extension: ".ycnote",
  mediaType: "application/vnd.yichen.notebook+json",
  format: "yichen-notebook",
  version: 1,
  documentVersion: 1,
} as const);
