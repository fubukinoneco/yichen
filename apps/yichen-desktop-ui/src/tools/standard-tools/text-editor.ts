import {
  DocumentEditor,
  type DocumentEditorConfig,
} from "../document-editor/editor-adapter.js";
import {
  loadOfficeDeck,
  loadOfficeExchange,
  loadOfficeWorkbook,
  loadOfficeWriteBack,
  OFFICE_TEXT_EDITOR_CAPABILITIES,
  type OfficeTextEditorCapabilities,
} from "../office/capabilities.js";
import { TextEditorTool } from "../text-editor/text-editor.js";
import {
  TEXT_EDITOR_FRONTEND_FEATURE_SLICES,
  TEXT_EDITOR_FRONTEND_PACKAGE_ID,
  TEXT_EDITOR_FRONTEND_TOOL_IDS,
  TEXT_EDITOR_FRONTEND_VERSION,
} from "./text-editor-metadata.js";
import { createPlainTextEditorBuffer } from "./text-editor-plain.js";
import type { StandardTextEditorTool } from "./types.js";

export type HostOfficeTextEditorTool = StandardTextEditorTool &
  OfficeTextEditorCapabilities;

export const standardTextEditorTool: HostOfficeTextEditorTool = Object.freeze({
  kind: "renderer",
  packageId: TEXT_EDITOR_FRONTEND_PACKAGE_ID,
  toolIds: TEXT_EDITOR_FRONTEND_TOOL_IDS,
  version: TEXT_EDITOR_FRONTEND_VERSION,
  featureSlices: TEXT_EDITOR_FRONTEND_FEATURE_SLICES,
  createBuffer: createPlainTextEditorBuffer,
  createDocumentEditor,
  renderer: TextEditorTool,
  officeCapabilities: OFFICE_TEXT_EDITOR_CAPABILITIES,
  loadOfficeWorkbook,
  loadOfficeDeck,
  loadOfficeExchange,
  loadOfficeWriteBack,
});

export function createDocumentEditor(
  container: HTMLDivElement,
  config: DocumentEditorConfig,
): DocumentEditor {
  return new DocumentEditor(container, config);
}

export function requireStandardTextEditorTool(): HostOfficeTextEditorTool {
  return standardTextEditorTool;
}

export type {
  DocumentEditor,
  DocumentEditorConfig,
} from "../document-editor/editor-adapter.js";
export type { DocumentEditorPresentation } from "../document-editor/presentation.js";
export type {
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorHandle,
  TextEditorPresentation,
  TextEditorRenderer,
  TextEditorSelectionSnapshot,
  TextEditorToolProps,
} from "./text-editor-contract.js";
export type {
  PlainTextEditorBuffer,
  PlainTextEditorBufferSelection,
  PlainTextEditorBufferSnapshot,
} from "./text-editor-plain.js";
export type { StandardTextEditorTool } from "./types.js";
