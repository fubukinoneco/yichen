export type {
  TextEditorHandle,
  TextEditorSelectionSnapshot,
  TextEditorToolProps,
} from "../standard-tools/text-editor-contract.js";
export { TextEditorTool } from "./text-editor.js";
export {
  createTextEditorSubmission,
  serializedContentBytes,
  textEditorContractVersion,
  validateTextEditorConfiguration,
  validateTextEditorContent,
  wrapTextSelection,
} from "./text-editor-state.js";
