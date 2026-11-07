import { createPlainTextEditorBuffer } from "../text-editor/plain-text-buffer.js";
import {
  TEXT_EDITOR_FRONTEND_PACKAGE_ID,
  TEXT_EDITOR_FRONTEND_TOOL_IDS,
  TEXT_EDITOR_FRONTEND_VERSION,
} from "./text-editor-metadata.js";

export const standardPlainTextEditorTool = Object.freeze({
  packageId: TEXT_EDITOR_FRONTEND_PACKAGE_ID,
  toolIds: TEXT_EDITOR_FRONTEND_TOOL_IDS,
  version: TEXT_EDITOR_FRONTEND_VERSION,
  featureSlices: Object.freeze(["text.plain"]),
  createBuffer: createPlainTextEditorBuffer,
});

export function requireStandardPlainTextEditorTool() {
  return standardPlainTextEditorTool;
}

export type { PlainTextEditorBuffer, PlainTextEditorBufferSelection, PlainTextEditorBufferSnapshot } from "../text-editor/plain-text-buffer.js";
export { createPlainTextEditorBuffer };
