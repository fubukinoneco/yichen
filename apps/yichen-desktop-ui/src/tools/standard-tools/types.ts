import type {
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenRequest,
  MediaSourceOpenResult,
  NetworkMediaSourceOpenRequest,
  NetworkMediaSourceOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  ComponentLlmWorkbenchHandle,
  ComponentLlmWorkbenchScope,
} from "../../platform/component-llm-workbench-runtime.js";
import type {
  ComponentUserDataHandle,
  ComponentUserDataScope,
} from "../../platform/component-user-data-runtime.js";
import type { createAnnotationStore } from "../annotation-store/index.js";
import type {
  appendCollectionPage,
  changeCollectionQuery,
  createCollectionQuery,
  queryNextPage,
  queryTreeChildren,
} from "../collection/collection-state.js";
import type {
  CollectionCapabilities,
  CollectionViewTool,
} from "../collection/collection-view.js";
import type {
  exportDocument,
  exportRichDocument,
  exportPdfPages,
  importDocumentBytes,
  importDocumentFile,
} from "../document-io/index.js";
import type {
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
import type {
  createMediaPlayer,
  createMediaPlayerForElement,
} from "../media-player/index.js";
import type {
  openLocalFileMediaSourceReference,
  openMediaSourceReference,
  openNetworkMediaSourceReference,
  releaseMediaSourceReference,
} from "../media-source.js";
import type {
  createMusicTool,
  parseLyricsText,
  syncLyricsCues,
} from "../music-tool/index.js";
import type {
  confirmationViewFromRequest,
  EmptyState,
  ErrorState,
  FormFieldErrors,
  fieldControlId,
  TaskProgressView,
} from "../operation-feedback.js";
import type {
  SpreadsheetExportXlsxRequest,
  SpreadsheetExportXlsxResult,
} from "../spreadsheet-io/index.js";
import type {
  createSystemFileByteSource,
  enumerateSystemDirectory,
  readSystemFile,
  releaseSystemFileReferences,
  renewSystemFileReferences,
  saveSystemFile,
  saveSystemResourceFile,
  selectSystemFiles,
} from "../system-file-picker.js";
import type { createPlainTextEditorBuffer } from "../text-editor/plain-text-buffer.js";
import type {
  parseTimedText,
  TimedTextDocument,
  TimedTextFormat,
} from "../timed-text/index.js";
import type {
  fetchVideoDanmaku,
  VideoToolSurface,
  videoDanmakuCuesToTimedCues,
} from "../video-tool/index.js";
import type { TextEditorRenderer } from "./text-editor-contract.js";
import type { createDocumentEditor } from "./text-editor.js";

export type StandardFrontendToolBase = Readonly<{
  packageId: string;
  toolIds: ReadonlyArray<string>;
  version: string;
  featureSlices: ReadonlyArray<string>;
}>;

export type StandardComponentUserDataTool = StandardFrontendToolBase &
  Readonly<{
    kind: "component_user_data";
    forScope: (scope: ComponentUserDataScope) => ComponentUserDataHandle;
  }>;

export type StandardLlmWorkbenchTool = StandardFrontendToolBase &
  Readonly<{
    kind: "llm_workbench";
    forScope: (
      scope: ComponentLlmWorkbenchScope,
    ) => ComponentLlmWorkbenchHandle;
  }>;

export type StandardSpreadsheetIoTool = StandardFrontendToolBase &
  Readonly<{
    kind: "spreadsheet_writer";
    exportXlsx: (
      request: SpreadsheetExportXlsxRequest,
    ) => Promise<SpreadsheetExportXlsxResult>;
  }>;

export type StandardTextEditorTool = StandardFrontendToolBase &
  Readonly<{
    kind: "renderer";
    renderer: TextEditorRenderer;
    createBuffer: typeof createPlainTextEditorBuffer;
    createDocumentEditor: typeof createDocumentEditor;
  }>;

export type StandardCollectionTool = StandardFrontendToolBase &
  Readonly<{
    kind: "collection_renderer";
    renderer: typeof CollectionViewTool;
    appendPage: typeof appendCollectionPage;
    changeQuery: typeof changeCollectionQuery;
    createQuery: typeof createCollectionQuery;
    nextPage: typeof queryNextPage;
    treeChildren: typeof queryTreeChildren;
  }>;

export type StandardFeedbackTool = StandardFrontendToolBase &
  Readonly<{
    kind: "feedback_renderers";
    confirmation: typeof confirmationViewFromRequest;
    empty: typeof EmptyState;
    error: typeof ErrorState;
    fieldControlId: typeof fieldControlId;
    form: typeof FormFieldErrors;
    task: typeof TaskProgressView;
  }>;

export type StandardDocumentIoTool = StandardFrontendToolBase &
  Readonly<{
    kind: "document_converter";
    importBytes: typeof importDocumentBytes;
    importFile: typeof importDocumentFile;
    exportDocument: typeof exportDocument;
    exportTextDocument: typeof exportRichDocument;
    inspectNativeExport: typeof import("../document-io/native-export-plan.js").inspectNativeExport;
    exportNativeDocument: typeof import("../document-io/native-export-plan.js").exportNativeDocument;
    exportDocx: typeof import("../document-io/native-document-export.js").exportDocx;
    exportPdfPages: typeof exportPdfPages;
  }>;

export type StandardMediaPlayerTool = StandardFrontendToolBase &
  Readonly<{
    kind: "media_player";
    create: typeof createMediaPlayer;
    createForElement: typeof createMediaPlayerForElement;
    openReference: typeof openMediaSourceReference;
    openLocalFileMediaSourceReference?: typeof openLocalFileMediaSourceReference;
    openNetworkReference: typeof openNetworkMediaSourceReference;
    releaseReference: typeof releaseMediaSourceReference;
  }>;

export type StandardVideoTool = StandardFrontendToolBase &
  Readonly<{
    kind: "video_tool";
    Surface: typeof VideoToolSurface;
    openLocalReference: (
      request: Omit<MediaSourceOpenRequest, "kind">,
    ) => Promise<MediaSourceOpenResult>;
    openLocalFileMediaSourceReference?: (
      request: Omit<LocalFileMediaSourceOpenRequest, "kind">,
    ) => Promise<MediaSourceOpenResult>;
    openNetworkReference: (
      request: Omit<NetworkMediaSourceOpenRequest, "kind">,
    ) => Promise<NetworkMediaSourceOpenResult>;
    releaseReference: typeof releaseMediaSourceReference;
    parseTimedText: (
      bytes: Uint8Array,
      sourceName: string,
      format: TimedTextFormat | null,
    ) => TimedTextDocument;
    fetchDanmaku: typeof fetchVideoDanmaku;
    danmakuToTimedCues: typeof videoDanmakuCuesToTimedCues;
  }>;

export type StandardMusicTool = StandardFrontendToolBase &
  Readonly<{
    kind: "music_tool";
    create: typeof createMusicTool;
    parseLyrics: typeof parseLyricsText;
    syncLyrics: typeof syncLyricsCues;
    openLocalReference: (
      request: Omit<MediaSourceOpenRequest, "kind">,
    ) => Promise<MediaSourceOpenResult>;
    openLocalFileMediaSourceReference?: (
      request: Omit<LocalFileMediaSourceOpenRequest, "kind">,
    ) => Promise<MediaSourceOpenResult>;
    openNetworkReference: (
      request: Omit<NetworkMediaSourceOpenRequest, "kind">,
    ) => Promise<NetworkMediaSourceOpenResult>;
    releaseReference: typeof releaseMediaSourceReference;
  }>;

export type StandardDocumentReaderTool = StandardFrontendToolBase &
  Readonly<{
    kind: "document_reader";
    createProtocol: typeof createDocumentReaderProtocolAdapter;
    formats: typeof listDocumentReaderFormats;
    open: typeof openDocumentReader;
    openSource: typeof openDocumentReaderSource;
    openSourceTracked: typeof openDocumentReaderSourceTracked;
    openTracked: typeof openDocumentReaderTracked;
    pickerExtensions: typeof documentReaderPickerExtensions;
    sourceLimitForName: typeof documentReaderSourceLimitForName;
    renderer: typeof DocumentReaderPageRenderer;
    selectFormats: typeof selectDocumentReaderFormats;
  }>;

export type StandardTimedTextTool = StandardFrontendToolBase &
  Readonly<{
    kind: "timed_text_parser";
    parse: typeof parseTimedText;
  }>;

export type StandardAnnotationStoreTool = StandardFrontendToolBase &
  Readonly<{
    kind: "annotation_store";
    forScope: typeof createAnnotationStore;
  }>;

export type StandardFilePickerTool = StandardFrontendToolBase &
  Readonly<{
    kind: "adapter";
    select: typeof selectSystemFiles;
    createByteSource: typeof createSystemFileByteSource;
    enumerateDirectory: typeof enumerateSystemDirectory;
    readFile: typeof readSystemFile;
    releaseReferences: typeof releaseSystemFileReferences;
    renewReferences: typeof renewSystemFileReferences;
    saveFile: typeof saveSystemFile;
    saveResourceFile: typeof saveSystemResourceFile;
  }>;

export type StandardFrontendToolRegistration =
  | StandardTextEditorTool
  | StandardComponentUserDataTool
  | StandardLlmWorkbenchTool
  | StandardSpreadsheetIoTool
  | StandardCollectionTool
  | StandardFeedbackTool
  | StandardDocumentIoTool
  | StandardMediaPlayerTool
  | StandardMusicTool
  | StandardDocumentReaderTool
  | StandardTimedTextTool
  | StandardVideoTool
  | StandardAnnotationStoreTool
  | StandardFilePickerTool;

export type { CollectionCapabilities };
