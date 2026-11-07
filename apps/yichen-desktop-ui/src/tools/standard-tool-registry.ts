import {
  requireStandardAnnotationStoreTool,
  standardAnnotationStoreTool,
} from "./standard-tools/annotation-store.js";
import {
  requireStandardCollectionTool,
  standardCollectionTool,
} from "./standard-tools/collection.js";
import {
  requireStandardComponentUserDataTool,
  standardComponentUserDataTool,
} from "./standard-tools/component-user-data.js";
import {
  requireStandardDocumentIoTool,
  standardDocumentIoTool,
} from "./standard-tools/document-io.js";
import {
  requireStandardDocumentReaderTool,
  standardDocumentReaderTool,
} from "./standard-tools/document-reader.js";
import {
  requireStandardLlmWorkbenchTool,
  standardLlmWorkbenchTool,
} from "./standard-tools/llm-workbench.js";
import {
  requireStandardMediaPlayerTool,
  standardMediaPlayerTool,
} from "./standard-tools/media-player.js";
import {
  requireStandardMusicTool,
  standardMusicTool,
} from "./standard-tools/music.js";
import {
  requireStandardFeedbackTool,
  standardFeedbackTool,
} from "./standard-tools/operation-feedback.js";
import {
  requireStandardSpreadsheetIoTool,
  standardSpreadsheetIoTool,
} from "./standard-tools/spreadsheet-io.js";
import {
  requireStandardFilePickerTool,
  standardFilePickerTool,
} from "./standard-tools/system-file-picker.js";
import {
  requireStandardTextEditorTool,
  standardTextEditorTool,
} from "./standard-tools/text-editor.js";
import {
  requireStandardTimedTextTool,
  standardTimedTextTool,
} from "./standard-tools/timed-text.js";
import type { StandardFrontendToolRegistration } from "./standard-tools/types.js";
import {
  requireStandardVideoTool,
  standardVideoTool,
} from "./standard-tools/video.js";

const registrations: ReadonlyArray<StandardFrontendToolRegistration> =
  Object.freeze([
    standardAnnotationStoreTool,
    standardCollectionTool,
    standardComponentUserDataTool,
    standardDocumentIoTool,
    standardDocumentReaderTool,
    standardLlmWorkbenchTool,
    standardMediaPlayerTool,
    standardMusicTool,
    standardFeedbackTool,
    standardSpreadsheetIoTool,
    standardFilePickerTool,
    standardTextEditorTool,
    standardTimedTextTool,
    standardVideoTool,
  ]);

export function listStandardFrontendTools(): ReadonlyArray<StandardFrontendToolRegistration> {
  return registrations;
}

export function resolveStandardFrontendTool(
  packageId: string,
): StandardFrontendToolRegistration | null {
  return (
    registrations.find(
      (registration) => registration.packageId === packageId,
    ) ?? null
  );
}

export type {
  CollectionCapabilities,
  StandardAnnotationStoreTool,
  StandardCollectionTool,
  StandardComponentUserDataTool,
  StandardDocumentIoTool,
  StandardDocumentReaderTool,
  StandardFeedbackTool,
  StandardFilePickerTool,
  StandardFrontendToolRegistration,
  StandardLlmWorkbenchTool,
  StandardMediaPlayerTool,
  StandardMusicTool,
  StandardSpreadsheetIoTool,
  StandardTextEditorTool,
  StandardTimedTextTool,
  StandardVideoTool,
} from "./standard-tools/types.js";
export {
  requireStandardAnnotationStoreTool,
  requireStandardCollectionTool,
  requireStandardComponentUserDataTool,
  requireStandardDocumentIoTool,
  requireStandardDocumentReaderTool,
  requireStandardFeedbackTool,
  requireStandardFilePickerTool,
  requireStandardLlmWorkbenchTool,
  requireStandardMediaPlayerTool,
  requireStandardMusicTool,
  requireStandardSpreadsheetIoTool,
  requireStandardTextEditorTool,
  requireStandardTimedTextTool,
  requireStandardVideoTool,
};
