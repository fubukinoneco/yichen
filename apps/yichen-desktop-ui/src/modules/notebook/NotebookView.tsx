import type React from "react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  BookOpen,
  FolderOpen,
  FileText,
  Plus,
  ChevronRight,
  ChevronLeft,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Undo2,
  Redo2,
  Save,
  Download,
  Upload,
  Printer,
  MoreHorizontal,
  Bold,
  Italic,
  Underline,
  Strikethrough,
  AlignLeft,
  AlignCenter,
  AlignRight,
  List,
  ListOrdered,
  Table2,
  ImagePlus,
  Link2,
  Search,
  X,
  Check,
  CheckCheck,
  FilePlus2,
  LayoutTemplate,
  MessageSquareText,
  Shapes,
  Braces,
  Settings2,
  Pencil,
  Copy,
  Trash2,
  UnfoldVertical,
  ArrowDownToLine,
  AlertCircle,
  Eye,
  TextCursorInput,
  CornerDownRight,
  Paintbrush,
  ChevronDown,
  Square,
  Palette,
  Minus,
  ZoomIn,
  ZoomOut,
  Maximize2,
  Columns3,
  RotateCcw,
  ClipboardCheck,
} from "lucide-react";
import { corrections, openQuestions, requirements } from "./review-data.js";
import { UpdatedReview } from "./review-updates.js";
import { NotesReview } from "./notes-review.js";
import { EngineeringReview } from "./engineering-review.js";
import { ProductionReview } from "./production-review.js";
import {
  clone,
  defaultPage,
  emptyFlow,
  paperSizes,
  uid,
  type NotebookDocument,
  type ElementData,
  type PageTemplate,
  type FlowData,
  type PageSpec,
  type EditorStatus,
  type DocumentNote,
  type CanvasNode,
  type LeafAnchor,
  type LeafDocument,
  type LeafReferenceLocation,
} from "../../tools/document-core/contracts.js";
import type {
  DocumentEditor,
  AnnotationSelection,
  DocumentObjectDoubleClick,
  InsertionPoint,
  DocumentEditorConfig,
  SemanticBuilderDraft,
  InkEditorDraft,
  ObjectFieldEditorDraft,
} from "../../tools/document-editor/index.js";
import { NativeExportPanel } from "./native-export-dialog.js";
import {
  newLeaf,
  encodeNative,
  getFullSnapshot,
  validateDocument,
} from "../../tools/document-core/document-model.js";
import { useNotebook } from "./use-notebook.js";
import {
  diagramImage,
  duplicateObject,
  elementText,
  leafOf,
  leafIdFromUrl,
  makeLeafAnchor,
  makeSemantic,
  makeSymbol,
  mechanicalOutput,
  semanticOf,
  symbolOf,
  walkElements,
  hasLeafReferences,
  type DiagramLayout,
  type SemanticObject,
} from "../../tools/document-core/objects.js";
import {
  DocumentNavigation,
  DocumentRibbon,
  LibrarySurface,
} from "./workspace-chrome.js";
import { NotesSidebar } from "./notes-sidebar.js";
import {
  anchorState,
  withoutAnnotationAnchors,
  isHiddenDocumentElement,
} from "../../tools/document-core/annotation-anchors.js";
import {
  blankPageUnit,
  combinePageUnit,
  stampPageUnit,
} from "../../tools/document-core/page-units.js";
import {
  naturalLanguageProjection,
  projectionText,
} from "../../tools/document-core/document-projection.js";
import { SemanticBuilder } from "../../tools/document-editor/index.js";
import { rasterSemantic } from "../../tools/document-editor/index.js";
import {
  CanvasWorkspace,
  createCanvasWorkspaceInteractionState,
  type CanvasWorkspaceDraft,
  type CanvasSelection,
  type CanvasObjectHit,
  type CanvasLocateRequest,
} from "../../tools/document-editor/index.js";
import {
  canvasOf,
  surfaceOf,
  leafReferences,
  leafAnchorState,
  collectDocumentAnnotationIds,
  deleteLeafBook,
  legacyAnnotationToLeaf,
} from "../../tools/document-core/leaf-annotations.js";
import { unlinkLeafLocation } from "../../tools/document-core/leaf-reference-edit.js";
import { bindCanvasText } from "../../tools/document-core/canvas-text.js";
import { LeafBooksPanel } from "./leaf-books-panel.js";
import {
  nearestObjectField,
  updateObjectField,
} from "../../tools/document-core/object-fields.js";
import {
  ObjectFieldEditor,
  type ObjectFieldSession,
} from "../../tools/document-editor/index.js";
import { InkEditor } from "../../tools/document-editor/index.js";
import { inkOf } from "../../tools/document-core/ink-object.js";
import { rasterInk } from "../../tools/document-editor/index.js";
import {
  constructionFromLegacy,
  mechanicalRule,
} from "../../tools/document-core/semantic-construction.js";
import { requireStandardTextEditorTool } from "../../tools/standard-tools/text-editor.js";
import {
  createDocumentEditorInteractionState,
  type DocumentEditorInteractionState,
} from "../../tools/document-editor/index.js";
import {
  useNotebookViewState,
  type NotebookViewStateOwner,
} from "./view-state.js";
import { OriginalSourceWorkspace } from "./original-source-workspace.js";
import "./notebook.css";
import "./workspace-layout.css";
import "./calibration.css";
import "./leaf-books.css";
import "./presentation.css";
import { CommandButton, IconButton, Modal } from "./ui-controls.js";
import { NotebookOfficeWorkspace } from "./office-workspace.js";
import { OfficeRecoveryList } from "./office-recovery.js";
import { NotebookFileBar } from "./file-workspace.js";
import { getNotebookFileImportPort } from "./host-ports.js";
import { NotebookImportDialog } from "./notebook-import-dialog.js";
import { useNotebookFileImport } from "./use-notebook-import.js";
import "./file-workspace.css";

const safeName = (name: string) =>
  name.replace(/[\\/:*?"<>|]/g, "_").slice(0, 100) || "未命名文档";
const flowOf = (doc: NotebookDocument, id: string) =>
  id === "main"
    ? doc.content
    : (doc.leaves.find((x) => x.id === id)?.content ?? doc.content);
const pageOf = (doc: NotebookDocument, id: string) =>
  id === "main"
    ? doc.page
    : (doc.leaves.find((x) => x.id === id)?.page ?? doc.page);
function setFlow(doc: NotebookDocument, id: string, flow: FlowData) {
  if (id === "main") doc.content = flow;
  else {
    const leaf = doc.leaves.find((x) => x.id === id);
    if (leaf) leaf.content = flow;
  }
}
function replaceById(
  list: ElementData[],
  ids: Set<string>,
  replacement: ElementData[],
  inserted = { value: false },
): ElementData[] {
  const out: ElementData[] = [];
  for (const item of list) {
    if (item.id && ids.has(item.id)) {
      if (!inserted.value) {
        out.push(...clone(replacement));
        inserted.value = true;
      }
      continue;
    }
    const el = clone(item);
    if (Array.isArray(el.valueList))
      el.valueList = replaceById(
        el.valueList as ElementData[],
        ids,
        replacement,
        inserted,
      );
    const control = el.control as { value?: ElementData[] } | undefined;
    if (Array.isArray(control?.value))
      control.value = replaceById(control.value, ids, replacement, inserted);
    if (Array.isArray(el.trList))
      for (const row of el.trList as { tdList: { value: ElementData[] }[] }[])
        for (const cell of row.tdList)
          cell.value = replaceById(cell.value, ids, replacement, inserted);
    out.push(el);
  }
  return out;
}
function isObject(el: ElementData) {
  return el.type === "image";
}
function uniqueObject(flow: FlowData, id: string): ElementData | undefined {
  const matches: ElementData[] = [];
  for (const zone of [flow.header, flow.main, flow.footer])
    walkElements(zone, (el) => {
      if (el.id === id) matches.push(el);
    });
  return matches.length === 1 ? matches[0] : undefined;
}
type LeafDraft = {
  docId: string;
  flowId: string;
  editor: DocumentEditor | null;
  fingerprint?: string;
  text?: AnnotationSelection | undefined;
  point?: InsertionPoint | undefined;
  objectId?: string;
  canvas?: CanvasSelection;
  unbound: boolean;
};
type EditorCallbacks = Partial<
  Pick<
    DocumentEditorConfig,
    "onChange" | "onStatus" | "onLeafOpen" | "onObjectDoubleClick" | "onWarning"
  >
>;
type RetainedEditor = {
  mount: HTMLDivElement;
  instance: DocumentEditor;
  callbacks: EditorCallbacks;
};

export interface NotebookViewProps {
  instanceId: string;
  presentation: "read" | "quick" | "full";
  projection: "window" | "full_page";
  onTitleChange?: (title: string) => void;
}

export function NotebookView(props: NotebookViewProps) {
  const book = useNotebook(props.instanceId, {
    presentation: props.presentation,
    projection: props.projection,
  });
  const fileImport = useNotebookFileImport(
    props.presentation === "full" ? getNotebookFileImportPort() : undefined,
    book.controller.sessionId,
  );
  const inputSurface = useId();
  const interactionState = book.controller.retainResource(
    "ui:moduleInteraction",
    () => createDocumentEditorInteractionState(),
  );
  useEffect(
    () =>
      book.controller.registerHandoffGuard(`module-input:${inputSurface}`, () =>
        interactionState.waitForComposition(),
      ),
    [book.controller, interactionState, inputSurface],
  );
  useEffect(
    () => () => interactionState.setComposing(inputSurface, false),
    [interactionState, inputSurface],
  );
  return (
    <div
      className="notebook-view"
      data-notebook-instance={props.instanceId}
      data-presentation={props.presentation}
      data-projection={props.projection}
      onCompositionStartCapture={() =>
        interactionState.setComposing(inputSurface, true)
      }
      onCompositionEndCapture={() =>
        interactionState.setComposing(inputSurface, false)
      }
    >
      {book.office ? <NotebookOfficeWorkspace {...props} book={book} onImportFile={fileImport.open} /> : book.sourceSession ? (
        <OriginalSourceWorkspace
          key={book.controller.sessionId}
          {...props}
          book={book}
          onImportFile={fileImport.open}
          renderDesignReview={(current, viewOwner) => (
            <NotebookDesignReview current={current} viewOwner={viewOwner} />
          )}
        />
      ) : (
        <NotebookWorkspace
          key={book.controller.sessionId}
          {...props}
          book={book}
          onImportFile={fileImport.open}
          interactionState={interactionState}
        />
      )}
      {fileImport.screen && <NotebookImportDialog screen={fileImport.screen} close={fileImport.close}
        save={fileImport.save} chooseAgain={fileImport.chooseAgain} />}
    </div>
  );
}

function NotebookDesignReview({
  current,
  viewOwner,
}: {
  current: React.ReactNode;
  viewOwner: NotebookViewStateOwner;
}) {
  const [section, setSection] = useNotebookViewState<
    "engineering" | "baseline" | "templates" | "formats" | "notes"
  >(viewOwner, "reviewSection", "engineering");
  return (
    <section className="review-workspace" aria-label="设计审查">
      <nav className="review-navigation" aria-label="审查分类">
        {([
          ["engineering", "当前能力"],
          ["baseline", "历史设计基线"],
          ["templates", "历史模板审查"],
          ["formats", "历史格式审查"],
          ["notes", "历史备注审查"],
        ] as const).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={section === id ? "active" : ""}
            aria-current={section === id ? "page" : undefined}
            onClick={() => setSection(id)}
          >
            {label}
          </button>
        ))}
      </nav>
      {section === "engineering" ? (
        <div className="notebook-review-current">
          <p className="audit-note notebook-review-status">
            <AlertCircle size={18} />
            工作簿与演示使用共享内核及独立原生模型。外部格式按受测范围查看、逐项确认后保存副本；XLSX 原处写回须在实际会话核验，不能等同于任意 Office 文件完整往返。
          </p>
          {current}
        </div>
      ) : (
        <div className="notebook-historical-review">
          <p className="audit-note notebook-review-status">
            2026-10-22 至 2026-10-23 原型设计记录；其中“本版”、实现状态与旧组件描述不代表当前生产能力。
          </p>
          {section === "baseline" ? (
            <>
              <ReviewSurface />
              <details className="notebook-history-extra">
                <summary>原型工程校准</summary>
                <EngineeringReview />
              </details>
            </>
          ) : section === "notes" ? (
            <NotesReview />
          ) : (
            <UpdatedReview section={section} />
          )}
        </div>
      )}
    </section>
  );
}

function NotebookWorkspace({
  instanceId,
  presentation,
  onTitleChange,
  book,
  onImportFile,
  interactionState,
}: NotebookViewProps & {
  book: ReturnType<typeof useNotebook>;
  onImportFile?: (() => void) | undefined;
  interactionState: DocumentEditorInteractionState;
}) {
  const viewOwner = useMemo(
    () => ({
      getViewState: <T,>() => book.controller.getViewState<T>(),
      setViewState: (value: unknown) =>
        book.controller.setViewState(value, book.projectionLease ?? undefined),
    }),
    [book.controller, book.projectionLease],
  );
  const [flowId, setFlowId] = useNotebookViewState(viewOwner, "flowId", "main");
  const [flowTrail, setFlowTrail] = useNotebookViewState<string[]>(
    viewOwner,
    "flowTrail",
    [],
  );
  const [readingNavigation, setReadingNavigation] = useState(false);
  const [surface, setSurface] = useNotebookViewState<
    "editor" | "library" | "review"
  >(viewOwner, "surface", "editor");
  const [outline, setOutline] = useState<
    { id: string; title: string; level: number }[]
  >([]);
  const [deleteTemplateId, setDeleteTemplateId] = useNotebookViewState(
    viewOwner,
    "deleteTemplateId",
    "",
  );
  const [readingPreview, setReading] = useNotebookViewState(
    viewOwner,
    "readingPreview",
    false,
  );
  const reading =
    presentation === "read" || (presentation === "full" && readingPreview);
  const full = presentation === "full";
  const [sidebar, setSidebar] = useNotebookViewState(
    viewOwner,
    "sidebar",
    false,
  );
  const [inspector, setInspector] = useNotebookViewState(
    viewOwner,
    "inspector",
    false,
  );
  const [ribbonCollapsed, setRibbonCollapsed] = useNotebookViewState(
    viewOwner,
    "ribbonCollapsed",
    false,
  );
  const [narrow, setNarrow] = useState(false);
  const [composeRequest, setComposeRequest] = useState(0);
  const [panel, setPanel] = useNotebookViewState<
    "document" | "object" | "structure"
  >(viewOwner, "panel", "document");
  const [status, setStatus] = useState<EditorStatus>({
    pages: 1,
    pageIndex: 1,
    selectionText: "",
  });
  const [zoom, setZoom] = useNotebookViewState(viewOwner, "zoom", 0.9);
  const [fit, setFit] = useNotebookViewState<"page" | "width" | false>(
    viewOwner,
    "fit",
    false,
  );
  const [moduleEnabled, setModuleEnabled] = useNotebookViewState(
    viewOwner,
    "moduleEnabled",
    true,
  );
  const [selectedObject, setSelectedObject] =
    useNotebookViewState<ElementData | null>(viewOwner, "selectedObject", null);
  const [checkedObjects, setCheckedObjects] = useNotebookViewState<string[]>(
    viewOwner,
    "checkedObjects",
    [],
  );
  const lastChecked = useRef<number | null>(null);
  const [dialog, setDialog] = useNotebookViewState<string | null>(
    viewOwner,
    "dialog",
    null,
  );
  const [toast, setToast] = useState("");
  const [busy, setBusy] = useState(false);
  const [showFind, setShowFind] = useNotebookViewState(
    viewOwner,
    "showFind",
    false,
  );
  const [transientFind, setTransientFind] = useState(false);
  const [query, setQuery] = useNotebookViewState(viewOwner, "query", ""),
    [replacement, setReplacement] = useNotebookViewState(
      viewOwner,
      "replacement",
      "",
    );
  const [name, setName] = useNotebookViewState(viewOwner, "name", "");
  const [selectedTemplate, setSelectedTemplate] = useNotebookViewState<string>(
    viewOwner,
    "selectedTemplate",
    "",
  );
  const [newKind, setNewKind] = useNotebookViewState<"paged" | "canvas">(
    viewOwner,
    "newKind",
    "paged",
  );
  const [templatePages, setTemplatePages] = useNotebookViewState(
    viewOwner,
    "templatePages",
    1,
  );
  const [templateCapture, setTemplateCapture] = useNotebookViewState<
    FlowData[]
  >(viewOwner, "templateCapture", []);
  const [canvasTarget, setCanvasTarget] = useNotebookViewState<string | null>(
    viewOwner,
    "canvasTarget",
    null,
  );
  const canvasSelection = book.controller.retainResource<{
    current: CanvasSelection;
  }>("ui:canvasSelection", () => ({ current: { point: { x: 80, y: 80 } } }));
  const canvasInteraction = book.controller.retainResource(
    "ui:canvasInteraction",
    () => createCanvasWorkspaceInteractionState(),
  );
  const canvasDrafts = book.controller.retainResource<
    Record<string, CanvasWorkspaceDraft>
  >("ui:canvasDrafts", () => ({}));
  const [canvasLocate, setCanvasLocate] =
    useNotebookViewState<CanvasLocateRequest | null>(
      viewOwner,
      "canvasLocate",
      null,
    );
  const [fieldSession, setFieldSession] =
    useNotebookViewState<ObjectFieldSession | null>(
      viewOwner,
      "fieldSession",
      null,
    );
  const [inkDraft, setInkDraft] = useNotebookViewState<ElementData | undefined>(
    viewOwner,
    "inkDraft",
    undefined,
  );
  const inkDestination = book.controller.retainResource<{
    current: {
      docId: string;
      flowId: string;
      nodeId?: string;
      objectId?: string;
      fingerprint?: string;
      editor: DocumentEditor | null;
    } | null;
  }>("ui:inkDestination", () => ({ current: null }));
  const leafDraft = book.controller.retainResource<{
    current: LeafDraft | null;
  }>("ui:leafDraft", () => ({ current: null }));
  const widgetDrafts = book.controller.retainResource<{
    semantic: SemanticBuilderDraft | undefined;
    ink: InkEditorDraft | undefined;
    field: ObjectFieldEditorDraft | undefined;
  }>("ui:widgetDrafts", () => ({
    semantic: undefined,
    ink: undefined,
    field: undefined,
  }));
  const [leafMode, setLeafMode] = useNotebookViewState<"new" | "reference">(
    viewOwner,
    "leafMode",
    "new",
  );
  const [leafKind, setLeafKind] = useNotebookViewState<"paged" | "canvas">(
    viewOwner,
    "leafKind",
    "paged",
  );
  const [referenceBookId, setReferenceBookId] = useNotebookViewState(
    viewOwner,
    "referenceBookId",
    "",
  );
  const [deleteLeafId, setDeleteLeafId] = useNotebookViewState(
    viewOwner,
    "deleteLeafId",
    "",
  );
  const [symbol, setSymbol] = useNotebookViewState(viewOwner, "symbol", "→"),
    [symbolDefinition, setSymbolDefinition] = useNotebookViewState(
      viewOwner,
      "symbolDefinition",
      "",
    );
  const [graphicSymbol, setGraphicSymbol] = useNotebookViewState(
    viewOwner,
    "graphicSymbol",
    false,
  );
  const [semanticDraft, setSemanticDraft] =
    useNotebookViewState<SemanticObject | null>(
      viewOwner,
      "semanticDraft",
      null,
    );
  const [semanticInsert, setSemanticInsert] = useNotebookViewState<
    "insert" | "range" | "replace" | "objects"
  >(viewOwner, "semanticInsert", "insert");
  const [semanticBlock, setSemanticBlock] = useNotebookViewState(
    viewOwner,
    "semanticBlock",
    false,
  );
  const [semanticWidth, setSemanticWidth] = useNotebookViewState(
    viewOwner,
    "semanticWidth",
    320,
  );
  const [currentTemplateName, setCurrentTemplateName] = useNotebookViewState(
    viewOwner,
    "currentTemplateName",
    "",
  );
  const [snapshotText, setSnapshotText] = useNotebookViewState(
    viewOwner,
    "snapshotText",
    "",
  );
  const [projectionJson, setProjectionJson] = useNotebookViewState(
    viewOwner,
    "projectionJson",
    "",
  );
  const [projectedText, setProjectedText] = useNotebookViewState(
    viewOwner,
    "projectedText",
    "",
  );
  const [snapshotTab, setSnapshotTab] = useNotebookViewState<
    "raw" | "projection" | "text"
  >(viewOwner, "snapshotTab", "raw");
  const [snapshotRevision, setSnapshotRevision] = useNotebookViewState(
    viewOwner,
    "snapshotRevision",
    0,
  );
  const [conflictComparison, setConflictComparison] = useNotebookViewState<{
    documentId: string;
    document: NotebookDocument | null;
  } | null>(viewOwner, "conflictComparison", null);
  const [comparisonLoading, setComparisonLoading] = useState(false);
  const container = useRef<HTMLDivElement>(null),
    stage = useRef<HTMLDivElement>(null);
  const editor = useRef<DocumentEditor | null>(null);
  const annotationDraft = book.controller.retainResource<{
    current: {
      editor: DocumentEditor;
      docId: string;
      flowId: string;
      selection: AnnotationSelection;
    } | null;
  }>("ui:annotationDraft", () => ({ current: null }));
  const pendingLocate = useRef<{
    noteId?: string;
    leafId?: string;
    referenceId?: string;
  } | null>(null);
  const imageInput = useRef<HTMLInputElement>(null),
    findInput = useRef<HTMLInputElement>(null);
  const bookRef = useRef(book);
  bookRef.current = book;
  const flowRef = useRef(flowId);
  flowRef.current = flowId;
  const selectedRef = useRef(selectedObject);
  selectedRef.current = selectedObject;
  const switchFlowRef = useRef<(id: string) => void>(() => {});
  const sourceCanEdit = book.sourceCapabilities?.actions.edit.enabled ?? true;
  const sourceCanSave = book.sourceCapabilities?.actions.save.enabled ?? true;
  const canEdit =
    !reading &&
    sourceCanEdit &&
    (!full || surface === "editor") &&
    book.saveState !== "conflict" &&
    !book.transitioning &&
    !!book.doc &&
    !!surfaceOf(book.doc, flowId);
  const canModifyDocument =
    full &&
    !reading &&
    sourceCanEdit &&
    book.saveState !== "conflict" &&
    !book.transitioning;
  const canSave =
    !reading &&
    sourceCanSave &&
    book.saveState !== "conflict" &&
    book.saveState !== "saving" &&
    !book.transitioning;
  const canEditRef = useRef(canEdit);
  canEditRef.current = canEdit;
  const canBuildRef = useRef(canModifyDocument && canEdit);
  canBuildRef.current = canModifyDocument && canEdit;
  const readOnlyReason =
    book.saveState === "conflict"
      ? "保存冲突 · 只读"
      : book.transitioning
        ? "正在切换文档"
        : reading
          ? "阅读模式 · 只读"
          : !sourceCanEdit
            ? `来源不可编辑 · ${book.sourceCapabilities?.actions.edit.reason || "未授权"}`
            : "";
  const gesture = useRef(0);
  const atomicEdit = useRef(false);
  const operations = book.controller.retainResource<Set<Promise<unknown>>>(
    "ui:acceptedOperations",
    () => new Set(),
  );
  const trackEdit = <T,>(task: () => Promise<T>): Promise<T> => {
    const pending = Promise.resolve().then(task);
    operations.add(pending);
    return pending.finally(() => operations.delete(pending));
  };
  const notify = useCallback((message: string) => {
    setToast(message);
  }, []);
  useEffect(() => {
    if (!toast) return;
    const id = setTimeout(() => setToast(""), 4500);
    return () => clearTimeout(id);
  }, [toast]);
  const run = useCallback(
    async (task: () => Promise<unknown>) => {
      try {
        await task();
      } catch (err) {
        notify(err instanceof Error ? err.message : String(err));
      }
    },
    [notify],
  );
  const runEdit = async (task: () => Promise<unknown>) => {
    try {
      await trackEdit(task);
    } catch (err) {
      notify(err instanceof Error ? err.message : String(err));
    }
  };
  useEffect(
    () =>
      book.controller.registerHandoffGuard(
        "notebook:accepted-ui-operations",
        async () => {
          await Promise.allSettled([...operations]);
          await editor.current?.waitForComposition();
          await canvasInteraction.waitForComposition();
        },
      ),
    [book.controller, operations, canvasInteraction],
  );
  const download = (blob: Blob, name: string) =>
    void run(async () => {
      const outcome = await book.exportBytes(
        new Uint8Array(await blob.arrayBuffer()),
        name,
        blob.type || "application/octet-stream",
        name.split(".").at(-1) || "bin",
      );
      if (outcome === "cancelled") notify("已取消另存，当前文档未改变。");
    });
  const syncEditor = useCallback(
    (next: NotebookDocument) => {
      const id =
        next.leaves.some((x) => x.id === flowRef.current) ||
        flowRef.current === "main"
          ? flowRef.current
          : "main";
      if (id !== flowRef.current) setFlowId(id);
      else if (surfaceOf(next, id)?.kind !== "canvas") {
        editor.current?.setContent(flowOf(next, id));
        editor.current?.configurePage(pageOf(next, id));
      }
      setSelectedObject(null);
      setCheckedObjects([]);
      setFieldSession(null);
    },
    [setFlowId, setSelectedObject, setCheckedObjects, setFieldSession],
  );
  const undo = useCallback(() => {
    if (!canEditRef.current) return;
    const next = bookRef.current.undo();
    if (next) syncEditor(next);
  }, [syncEditor]);
  const redo = useCallback(() => {
    if (!canEditRef.current) return;
    const next = bookRef.current.redo();
    if (next) syncEditor(next);
  }, [syncEditor]);
  const format = (action: string, value?: unknown) => {
    if (!canBuildRef.current) return;
    try {
      editor.current?.format(action, value);
    } catch (err) {
      notify(String(err));
    }
  };
  const activeDoc = book.doc;
  const activeTitle = activeDoc?.title,
    activeDocumentId = activeDoc?.id,
    hasActiveDocument = !!activeDoc;
  useEffect(() => {
    if (activeTitle !== undefined) onTitleChange?.(activeTitle);
  }, [activeTitle, onTitleChange]);
  useEffect(() => {
    if (full && book.currentBinding.kind === "library")
      setSurface((current) => current === "review" ? current : "library");
  }, [book.currentBinding.kind, full, setSurface]);
  useEffect(() => {
    if (!full && activeDocumentId) {
      setSurface("editor");
      bookRef.current.restoreCurrentBinding();
    }
  }, [full, activeDocumentId, setSurface]);
  useEffect(() => {
    if (!hasActiveDocument) return;
    const root =
      container.current?.closest<HTMLElement>(".notebook-view") ||
      stage.current?.closest<HTMLElement>(".notebook-view");
    if (!root) return;
    let wasNarrow = false;
    const update = () => {
      const next = root.clientWidth <= 900;
      setNarrow(next);
      if (next && !wasNarrow) {
        setSidebar(false);
        setInspector(false);
        setRibbonCollapsed(true);
        setFit("width");
      }
      wasNarrow = next;
    };
    const observer = new ResizeObserver(update);
    observer.observe(root);
    update();
    return () => observer.disconnect();
  }, [hasActiveDocument, setSidebar, setInspector, setRibbonCollapsed, setFit]);
  const isCanvas = activeDoc
    ? surfaceOf(activeDoc, flowId)?.kind === "canvas"
    : false;
  const activeCanvas = activeDoc ? canvasOf(activeDoc, flowId) : undefined;
  const activeLeaf = activeDoc?.leaves.find((x) => x.id === flowId);
  const activeFlow = activeDoc ? flowOf(activeDoc, flowId) : emptyFlow();
  const activePage = activeDoc ? pageOf(activeDoc, flowId) : defaultPage();
  const pageUnit =
    activeLeaf?.pageUnit ??
    (flowId === "main" ? activeDoc?.pageUnit : undefined) ??
    blankPageUnit();
  const contentWidth =
    ((paperSizes[activePage.paper][activePage.landscape ? 1 : 0] -
      activePage.margins[1] -
      activePage.margins[3]) *
      96) /
    25.4;
  const hasTemplateLeafRefs = hasLeafReferences(activeFlow);
  const saveLabel = {
    loading: "打开中",
    saved:
      book.source?.kind === "original_file" ? "已保存回原文件" : "已保存在本机",
    dirty: "未保存",
    saving: "保存中",
    error: "保存失败",
    conflict: "保存冲突",
  }[book.saveState];
  const objects: ElementData[] = [];
  walkElements(activeFlow.main, (el) => {
    if (isObject(el)) objects.push(el);
  });

  const lastSurface = book.controller.retainResource<{
    current: string | undefined;
  }>("ui:lastSurface", () => ({ current: undefined }));
  useEffect(() => {
    const next = `${book.documentSessionId}:${flowId}`;
    if (lastSurface.current !== undefined && lastSurface.current !== next) {
      setFieldSession(null);
      canvasSelection.current = { point: { x: 80, y: 80 } };
      setCanvasLocate(null);
    }
    lastSurface.current = next;
    setOutline([]);
  }, [
    book.documentSessionId,
    flowId,
    lastSurface,
    canvasSelection,
    setFieldSession,
    setCanvasLocate,
  ]);
  useEffect(() => {
    if (activeDoc && !surfaceOf(activeDoc, flowId)) {
      setFlowId("main");
      setSelectedObject(null);
      setFieldSession(null);
    }
  }, [activeDoc, flowId, setFlowId, setSelectedObject, setFieldSession]);
  const outlineSource = activeDoc && !isCanvas ? activeFlow : null;
  useEffect(() => {
    if (!outlineSource) {
      setOutline([]);
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      const instance = editor.current;
      if (!instance) return;
      void instance
        .outline()
        .then((items) => {
          if (!cancelled && editor.current === instance) setOutline(items);
        })
        .catch(() => {
          if (!cancelled) setOutline([]);
        });
    }, 180);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [outlineSource]);

  // Projection callbacks stay current without remounting the retained editor.
  const mountState = useRef({
    doc: activeDoc,
    zoom,
    presentation: reading ? ("read" as const) : presentation,
    viewOwner,
    setSelectedObject,
    setPanel,
    query,
  });
  mountState.current = {
    doc: activeDoc,
    zoom,
    presentation: reading ? "read" : presentation,
    viewOwner,
    setSelectedObject,
    setPanel,
    query,
  };
  useEffect(() => {
    const current = mountState.current,
      activeDoc = current.doc;
    if (
      !activeDoc ||
      !surfaceOf(activeDoc, flowId) ||
      isCanvas ||
      !container.current
    )
      return;
    const id = activeDoc.id,
      fid = flowId,
      token = ++gesture.current;
    const callbacks: EditorCallbacks = {
      onChange: (content, source) => {
        if (
          !canEditRef.current ||
          atomicEdit.current ||
          token !== gesture.current ||
          bookRef.current.current.current?.id !== id ||
          flowRef.current !== fid
        )
          return;
        bookRef.current.mutate(
          (d) => setFlow(d, fid, content),
          source === "command" ? undefined : `typing:${fid}`,
        );
      },
      onStatus: (next) => {
        if (token !== gesture.current) return;
        setStatus(next);
        if (next.selectedElement && isObject(next.selectedElement)) {
          mountState.current.setSelectedObject(clone(next.selectedElement));
          mountState.current.setPanel("object");
        }
      },
      onLeafOpen: (target) => {
        if (
          bookRef.current.current.current?.leaves.some((x) => x.id === target)
        )
          switchFlowRef.current(target);
        else notify("引用目标不在这份文档中。");
      },
      onObjectDoubleClick: (hit) => objectDoubleClick.current(hit),
      onWarning: notify,
    };
    const createEditor = (resource: RetainedEditor) =>
      requireStandardTextEditorTool().createDocumentEditor(resource.mount, {
        content: clone(flowOf(activeDoc, fid)),
        page: clone(pageOf(activeDoc, fid)),
        looseLeaf: fid !== "main",
        presentation: current.presentation,
        readOnly: !canEditRef.current,
        onChange: (...args) => resource.callbacks.onChange?.(...args),
        onStatus: (...args) => resource.callbacks.onStatus?.(...args),
        onLeafOpen: (...args) => resource.callbacks.onLeafOpen?.(...args),
        onObjectDoubleClick: (...args) =>
          resource.callbacks.onObjectDoubleClick?.(...args),
        onWarning: (...args) => resource.callbacks.onWarning?.(...args),
      });
    let created = false;
    const retained = book.controller.retainResource<RetainedEditor>(
      `editor:${book.documentSessionId}:${fid}`,
      () => {
        created = true;
        const resource = {
          mount: document.createElement("div"),
          callbacks: {} as EditorCallbacks,
          instance: null as unknown as DocumentEditor,
        };
        resource.instance = createEditor(resource);
        return resource;
      },
      (resource) => resource.instance.dispose(),
    );
    // Domain undo may change a different surface while this projection is detached.
    if (
      !created &&
      (JSON.stringify(retained.instance.read()) !==
        JSON.stringify(flowOf(activeDoc, fid)) ||
        JSON.stringify(retained.instance.getPage()) !==
          JSON.stringify(pageOf(activeDoc, fid)))
    ) {
      retained.instance.dispose();
      retained.mount.remove();
      retained.mount = document.createElement("div");
      retained.instance = createEditor(retained);
    }
    retained.callbacks = callbacks;
    const instance = retained.instance;
    instance.mount(container.current);
    const unregisterHandoff = book.controller.registerHandoffGuard(
      `editor:${book.documentSessionId}:${fid}`,
      () => instance.waitForComposition(),
    );
    editor.current = instance;
    instance.setPresentation(current.presentation);
    instance.setReadOnly(!canEditRef.current);
    instance.setScale(current.zoom);
    instance.find(current.query);
    instance.setAnnotationIds(collectDocumentAnnotationIds(activeDoc));
    const viewport = current.viewOwner.getViewState<
      Record<string, unknown>
    >()?.[`viewport:${id}:${fid}`] as { top: number; left: number } | undefined;
    const frame = requestAnimationFrame(() => {
      if (viewport && stage.current) {
        stage.current.scrollTop = viewport.top;
        stage.current.scrollLeft = viewport.left;
      }
    });
    return () => {
      cancelAnimationFrame(frame);
      unregisterHandoff();
      gesture.current++;
      if (retained.callbacks === callbacks) {
        retained.callbacks = {};
        instance.setReadOnly(true);
        retained.mount.remove();
      }
      if (editor.current === instance) editor.current = null;
    };
  }, [book.documentSessionId, flowId, isCanvas, book.controller, notify]);
  useEffect(() => {
    editor.current?.setReadOnly(!canEdit);
  }, [canEdit]);
  useEffect(() => {
    editor.current?.setPresentation(reading ? "read" : presentation);
  }, [reading, presentation]);
  useEffect(() => {
    if (activeDoc)
      editor.current?.setAnnotationIds(collectDocumentAnnotationIds(activeDoc));
  }, [activeDoc]);
  useEffect(() => {
    if (!stage.current) return;
    const update = () => {
      if (!fit || !hasActiveDocument || !stage.current || surface !== "editor")
        return;
      const [pw, ph] = paperSizes[activePage.paper],
        styles = getComputedStyle(stage.current);
      const width =
        stage.current.clientWidth -
        parseFloat(styles.paddingLeft) -
        parseFloat(styles.paddingRight);
      const height =
        stage.current.clientHeight -
        parseFloat(styles.paddingTop) -
        parseFloat(styles.paddingBottom);
      const widthScale =
        width / (((activePage.landscape ? ph : pw) * 96) / 25.4);
      const heightScale =
        height / (((activePage.landscape ? pw : ph) * 96) / 25.4);
      const next = Math.max(
        0.25,
        Math.min(1.5, widthScale, fit === "page" ? heightScale : 1.5),
      );
      setZoom(next);
      editor.current?.setScale(next);
    };
    const observer = new ResizeObserver(update);
    observer.observe(stage.current);
    update();
    return () => observer.disconnect();
  }, [
    fit,
    hasActiveDocument,
    activePage.paper,
    activePage.landscape,
    surface,
    setZoom,
  ]);
  const setDocumentZoom = useCallback(
    (value: number) => {
      const next = Math.max(0.3, Math.min(1.5, value));
      setFit(false);
      setZoom(next);
      editor.current?.setScale(next);
    },
    [setFit, setZoom],
  );
  const adjustDocumentZoom = useCallback(
    (delta: number) => {
      const current = mountState.current.zoom;
      if ((delta < 0 && current <= 0.3) || (delta > 0 && current >= 1.5))
        return;
      setDocumentZoom(current + delta);
    },
    [setDocumentZoom],
  );
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (
        !(event.target instanceof Element) ||
        event.target
          .closest("[data-notebook-instance]")
          ?.getAttribute("data-notebook-instance") !== instanceId
      )
        return;
      if ((full && dialog) || (full && surface !== "editor")) return;
      const target = event.target as HTMLElement;
      if (
        target.closest("input,textarea,[contenteditable]") &&
        !target.closest(".engine-mount")
      )
        return;
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") {
        event.preventDefault();
        event.stopImmediatePropagation();
        event.shiftKey ? redo() : undo();
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "y") {
        event.preventDefault();
        event.stopImmediatePropagation();
        redo();
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
        event.preventDefault();
        if (canEditRef.current) void run(() => bookRef.current.flush());
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        setShowFind(true);
        setTransientFind(true);
      }
      if ((event.ctrlKey || event.metaKey) && event.key === "0") {
        event.preventDefault();
        setFit("page");
      }
      if (
        (event.ctrlKey || event.metaKey) &&
        (event.key === "+" || event.key === "=" || event.key === "-")
      ) {
        event.preventDefault();
        adjustDocumentZoom(event.key === "-" ? -0.1 : 0.1);
      }
      if (event.altKey && event.key === "ArrowLeft" && flowTrail.length) {
        event.preventDefault();
        const previous = flowTrail.at(-1)!;
        setFlowTrail((items) => items.slice(0, -1));
        setFlowId(previous);
        setReadingNavigation(false);
      }
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [
    dialog,
    surface,
    full,
    instanceId,
    flowTrail,
    setFlowTrail,
    setFlowId,
    setFit,
    adjustDocumentZoom,
    setShowFind,
    run,
    undo,
    redo,
  ]);

  const changeDoc = (id: string) =>
    void run(async () => {
      await book.select(id);
      setFlowId("main");
      setSurface("editor");
      setSelectedObject(null);
      setCheckedObjects([]);
      setReading(false);
    });
  const switchFlow = (id: string) => {
    const doc = bookRef.current.current.current;
    if (!doc || !surfaceOf(doc, id)) {
      notify("引用目标不存在，当前文档未切换。");
      return;
    }
    if (id !== flowId) {
      setFlowTrail((items) => [...items.slice(-19), flowId]);
      setReadingNavigation(true);
    }
    setFlowId(id);
    setSelectedObject(null);
    setCheckedObjects([]);
    setPanel("document");
  };
  switchFlowRef.current = switchFlow;
  const readingNavigationFlow = readingNavigation ? flowId : null;
  useEffect(() => {
    if (!readingNavigationFlow) return;
    const timer = setTimeout(() => setReadingNavigation(false), 5000);
    return () => clearTimeout(timer);
  }, [readingNavigationFlow]);
  const editPage = (patch: Partial<PageSpec>) => {
    if (!canModifyDocument) return;
    const next = { ...activePage, ...patch };
    book.mutate((d) => {
      if (flowId === "main") d.page = clone(next);
      else d.leaves.find((l) => l.id === flowId)!.page = clone(next);
    });
    editor.current?.configurePage(next);
  };
  const openSemantic = (
    mode: "insert" | "range" | "replace" | "objects",
    target?: ElementData,
  ) => {
    if (!canBuildRef.current) return;
    widgetDrafts.semantic = undefined;
    if (!moduleEnabled) {
      notify("语义编辑已关闭，旧块仍然保留。");
      return;
    }
    const selected = target || selectedObject;
    let children: ElementData[] = [],
      source = selected ? semanticOf(selected) : null;
    if (mode === "range") children = editor.current?.selection().elements ?? [];
    if (mode === "objects")
      children = objects.filter((x) => x.id && checkedObjects.includes(x.id));
    if ((mode === "range" || mode === "objects") && !children.length) {
      notify("先选择正文或对象。");
      return;
    }
    if (mode === "replace" && source) {
      setSelectedObject(selected!);
      setSemanticDraft(clone(source));
      setSemanticWidth(Number(selected?.width) || 320);
      setSemanticBlock(selected?.imgDisplay === "block");
    } else {
      const el = makeSemantic({
        children,
        layout: mode === "insert" ? "branch" : "stack",
        ...(mode === "insert" ? { labels: ["主题", "第一项", "第二项"] } : {}),
      });
      const data = semanticOf(el)!;
      data.construction = constructionFromLegacy(
        data,
        Math.round(contentWidth),
      );
      data.construction.rule = mechanicalRule(data.construction.nodes);
      setSemanticDraft(data);
      setSemanticWidth(Math.round(contentWidth));
      setSemanticBlock(mode === "objects");
    }
    setSemanticInsert(mode);
    setDialog("semantic");
  };
  const openCanvasSemantic = (node?: CanvasNode) => {
    if (!canBuildRef.current || !moduleEnabled) {
      notify("语义块高级编辑未开启。");
      return;
    }
    widgetDrafts.semantic = undefined;
    setCanvasTarget(node?.id || null);
    const data = node
      ? clone(semanticOf(node.content)!)
      : semanticOf(makeSemantic({ layout: "stack", labels: ["新的记录"] }))!;
    if (!node) {
      data.construction = constructionFromLegacy(data, 500);
      data.construction.rule = mechanicalRule(data.construction.nodes);
    }
    setSemanticDraft(data);
    setSemanticWidth(node?.width || 500);
    setSemanticBlock(false);
    setSemanticInsert(node ? "replace" : "insert");
    setDialog("semantic");
  };
  const replaceObjects = (ids: string[], elements: ElementData[]) => {
    if (!activeDoc || !canEditRef.current) return;
    book.mutate((d) => {
      const flow = flowOf(d, flowId);
      flow.main = replaceById(flow.main, new Set(ids), elements);
    });
    editor.current?.setContent(flowOf(book.current.current!, flowId));
    const single = elements.length === 1 ? elements[0] : undefined;
    setSelectedObject(single && isObject(single) ? single : null);
    setCheckedObjects([]);
  };
  const saveSemantic = (draft: SemanticObject, width: number, block: boolean) =>
    void runEdit(async () => {
      if (!canEditRef.current || busy) return;
      const docId = book.current.current?.id,
        fid = flowId;
      setBusy(true);
      try {
        const contentWidth =
          ((paperSizes[activePage.paper][activePage.landscape ? 1 : 0] -
            activePage.margins[1] -
            activePage.margins[3]) *
            96) /
          25.4;
        const next = await rasterSemantic(
          makeSemantic({
            ...draft,
            width: Math.min(width, isCanvas ? 1600 : contentWidth),
            block,
            ...(semanticInsert === "replace" && !isCanvas && selectedObject?.id
              ? { id: selectedObject.id }
              : {}),
          }),
        );
        if (
          !canEditRef.current ||
          bookRef.current.current.current?.id !== docId ||
          flowRef.current !== fid
        )
          throw new Error("文档状态已改变，未写入语义块。");
        const pageHeight =
          ((paperSizes[activePage.paper][activePage.landscape ? 0 : 1] -
            activePage.margins[0] -
            activePage.margins[2]) *
            96) /
          25.4;
        if (!isCanvas && Number(next.height) > pageHeight) {
          notify(
            "当前图形高于一页可用区域，请拆分为较小的块。本版不自动切开内部图形。",
          );
          return;
        }
        if (isCanvas)
          book.mutate((d) => {
            const canvas = canvasOf(d, fid);
            if (!canvas) return;
            const existing = canvas.nodes.find((n) => n.id === canvasTarget);
            if (existing) {
              existing.content = next;
              existing.width = Number(next.width);
              existing.height = Number(next.height) + 22;
            } else
              canvas.nodes.push({
                id: uid("canvas-node"),
                ...canvasSelection.current.point,
                width: Number(next.width),
                height: Number(next.height) + 22,
                content: next,
              });
          });
        else if (semanticInsert === "replace")
          replaceObjects([selectedObject!.id!], [next]);
        else if (semanticInsert === "objects")
          replaceObjects(checkedObjects, [next]);
        else if (semanticInsert === "range")
          editor.current?.replaceSelection([next]);
        else editor.current?.insert([next]);
        setDialog(null);
        setSelectedObject(next);
        setPanel("object");
      } finally {
        setBusy(false);
      }
    });
  const openInk = (initial?: ElementData, nodeId?: string) => {
    const doc = book.current.current;
    if (!canBuildRef.current || !doc) return;
    widgetDrafts.ink = undefined;
    if (initial?.id && !nodeId && editor.current)
      initial = uniqueObject(editor.current.read(), initial.id) || initial;
    setInkDraft(initial ? clone(initial) : undefined);
    inkDestination.current = {
      docId: doc.id,
      flowId,
      ...(nodeId ? { nodeId } : {}),
      ...(initial?.id ? { objectId: initial.id } : {}),
      ...(initial ? { fingerprint: JSON.stringify(initial) } : {}),
      editor: editor.current,
    };
    setDialog("ink");
  };
  const objectForSession = (session: {
    docId: string;
    flowId: string;
    nodeId?: string;
    objectId: string;
    fingerprint?: string;
  }) => {
    const doc = bookRef.current.current.current;
    if (
      !canEditRef.current ||
      !doc ||
      doc.id !== session.docId ||
      flowRef.current !== session.flowId
    )
      throw new Error("原文档已切换或处于只读状态，未修改对象。");
    const object = session.nodeId
      ? canvasOf(doc, session.flowId)?.nodes.find(
          (node) => node.id === session.nodeId,
        )?.content
      : editor.current
        ? uniqueObject(editor.current.read(), session.objectId)
        : undefined;
    if (
      !object ||
      object.id !== session.objectId ||
      (session.fingerprint !== undefined &&
        JSON.stringify(object) !== session.fingerprint)
    )
      throw new Error("对象已改变，请关闭后重新选择输入框；未覆盖现有内容。");
    return object;
  };
  const writeObject = (next: ElementData, flow: string, nodeId?: string) => {
    if (nodeId) {
      bookRef.current.mutate((d) => {
        const node = canvasOf(d, flow)?.nodes.find((n) => n.id === nodeId);
        if (!node) throw new Error("对象已删除。");
        node.content = next;
        node.height = Math.max(node.height, Number(next.height) + 22);
      });
    } else {
      const content = editor.current!.read();
      for (const zone of ["header", "main", "footer"] as const)
        content[zone] = replaceById(content[zone], new Set([next.id!]), [next]);
      bookRef.current.mutate((d) => setFlow(d, flow, content));
      editor.current!.setContent(content);
    }
    setSelectedObject(next);
  };
  const saveInk = (source: ElementData) =>
    void runEdit(async () => {
      const target = inkDestination.current;
      if (!target || !canEditRef.current || busy) return;
      setBusy(true);
      try {
        if (target.objectId)
          objectForSession({ ...target, objectId: target.objectId });
        const next = await rasterInk(source),
          doc = bookRef.current.current.current;
        if (
          !canEditRef.current ||
          doc?.id !== target.docId ||
          flowRef.current !== target.flowId
        )
          throw new Error("文档状态已改变，未保存手写图。");
        const canvas = canvasOf(doc, target.flowId);
        if (!canvas) {
          const page = pageOf(doc, target.flowId);
          const max =
            ((paperSizes[page.paper][page.landscape ? 0 : 1] -
              page.margins[0] -
              page.margins[2]) *
              96) /
            25.4;
          if (Number(next.height) > max)
            throw new Error("手写图高于当前纸张可用区域，请缩小或拆分。");
        }
        if (target.objectId) {
          objectForSession({ ...target, objectId: target.objectId });
          writeObject(next, target.flowId, target.nodeId);
        } else if (canvas)
          bookRef.current.mutate((d) =>
            canvasOf(d, target.flowId)!.nodes.push({
              id: uid("canvas-node"),
              ...canvasSelection.current.point,
              width: Number(next.width),
              height: Number(next.height) + 22,
              content: next,
            }),
          );
        else if (editor.current === target.editor)
          editor.current?.insert([next]);
        else throw new Error("原编辑器已关闭，未保存手写图。");
        setDialog(null);
      } finally {
        setBusy(false);
      }
    });
  const objectDoubleClick = useRef<
    (hit: DocumentObjectDoubleClick | CanvasObjectHit) => void
  >(() => {});
  objectDoubleClick.current = (hit) => {
    if (!canBuildRef.current) return;
    const element = hit.element,
      nodeId = "nodeId" in hit ? hit.nodeId : undefined;
    if (semanticOf(element) && !moduleEnabled) {
      notify("语义编辑已关闭，图形和原始内容仍保留。");
      return;
    }
    if (
      !semanticOf(element) &&
      !inkOf(element) &&
      (element.extension as { kind?: string })?.kind !== "yichen.ink-preview"
    )
      return;
    try {
      setSelectedObject(element);
      const field = nearestObjectField(element, hit.point);
      widgetDrafts.field = undefined;
      if (field && element.id) {
        const sx = hit.bounds.width / Number(element.width),
          sy = hit.bounds.height / Number(element.height);
        setFieldSession({
          docId: bookRef.current.current.current!.id,
          flowId: flowRef.current,
          ...(nodeId ? { nodeId } : {}),
          objectId: element.id,
          fingerprint: JSON.stringify(element),
          field,
          rect: {
            left: hit.bounds.left + field.x * sx,
            top: hit.bounds.top + field.y * sy,
            width: field.width * sx,
            height: field.height * sy,
          },
        });
      } else if (semanticOf(element)) {
        if (nodeId) {
          const node = canvasOf(
            bookRef.current.current.current!,
            flowRef.current,
          )?.nodes.find((n) => n.id === nodeId);
          if (node) openCanvasSemantic(node);
        } else openSemantic("replace", element);
      } else openInk(element, nodeId);
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const saveObjectField = async (text: string) => {
    const session = fieldSession;
    if (!session) throw new Error("输入框编辑已关闭。");
    const source = objectForSession(session);
    if (semanticOf(source) && !moduleEnabled)
      throw new Error("语义编辑已关闭，未改写此块。");
    const edited = updateObjectField(source, session.field.id, text);
    const next = inkOf(edited)
      ? await rasterInk(edited)
      : await rasterSemantic(edited);
    objectForSession(session);
    if (!session.nodeId) {
      const page = pageOf(bookRef.current.current.current!, session.flowId);
      const max =
        ((paperSizes[page.paper][page.landscape ? 0 : 1] -
          page.margins[0] -
          page.margins[2]) *
          96) /
        25.4;
      if (Number(next.height) > max)
        throw new Error("内容超过一页可用高度，请在结构编辑中拆分此块。");
    }
    writeObject(next, session.flowId, session.nodeId);
    setFieldSession(null);
  };
  const openNew = (templateId?: string) => {
    setName("");
    setNewKind(templateId === "official.infinite-canvas" ? "canvas" : "paged");
    setSelectedTemplate(
      templateId === "official.infinite-canvas" ? "" : templateId || "",
    );
    setDialog("new");
  };
  const createDocument = () =>
    void run(async () => {
      const t =
        newKind === "paged"
          ? book.templates.find((x) => x.id === selectedTemplate)
          : undefined;
      await book.add(
        name || t?.name || (newKind === "canvas" ? "无限画布" : "未命名文档"),
        t?.content,
        t?.page,
        t,
        newKind,
      );
      setFlowId("main");
      setDialog(null);
      setSurface("editor");
      setReading(false);
      setSelectedObject(null);
    });
  const beginLeaf = (mode: "new" | "reference" = "new", unbound = false) => {
    const doc = book.current.current;
    if (!canEditRef.current || !doc) return;
    try {
      const draft: LeafDraft = {
        docId: doc.id,
        flowId,
        editor: editor.current,
        unbound,
      };
      if (!unbound && isCanvas) draft.canvas = clone(canvasSelection.current);
      else if (!unbound && editor.current) {
        const selected = editor.current.getStatus().selectedElement;
        if (selected?.type === "image" && selected.id)
          draft.objectId = selected.id;
        else {
          draft.text = editor.current.captureAnnotationSelection() || undefined;
          if (!draft.text) {
            draft.point = editor.current.captureInsertionPoint() || undefined;
            if (!draft.point)
              throw new Error(
                "请先在正文中放置光标，或在左侧新建不带引用的活页本。",
              );
          }
        }
        draft.fingerprint = JSON.stringify(editor.current.read());
      } else if (!unbound) throw new Error("当前编辑器未准备好。");
      leafDraft.current = draft;
      setName("");
      setLeafMode(mode);
      setLeafKind("paged");
      setSelectedTemplate("");
      setReferenceBookId(doc.leaves[0]?.id || "");
      setDialog("leaf");
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const createLeaf = () => {
    const doc = book.current.current,
      draft = leafDraft.current;
    if (!doc || !draft || !canEditRef.current) return;
    const beforeEditor = editor.current?.read();
    try {
      if (
        doc.id !== draft.docId ||
        flowId !== draft.flowId ||
        draft.editor !== editor.current
      )
        throw new Error("来源已切换，请重新选择引用位置。");
      if (
        draft.fingerprint !== undefined &&
        draft.fingerprint !== JSON.stringify(beforeEditor)
      )
        throw new Error("来源内容已改变，请重新选择引用位置。");
      const next = clone(doc),
        refId = uid("reference"),
        anchorId = uid("anchor");
      const template =
        leafKind === "paged"
          ? book.templates.find((t) => t.id === selectedTemplate)
          : undefined;
      const leaf =
        leafMode === "reference"
          ? next.leaves.find((l) => l.id === referenceBookId)
          : newLeaf(
              name.trim() || "补充记录",
              flowId,
              anchorId,
              template?.page || defaultPage(),
              { kind: leafKind, references: [] },
            );
      if (!leaf) throw new Error("请选择一个已有活页本。");
      if (leafMode === "new") {
        if (template) {
          leaf.content = template.unit
            ? combinePageUnit(stampPageUnit(template.unit))
            : clone(template.content);
          if (template.unit) leaf.pageUnit = clone(template.unit);
        }
        leaf.createdAt = leaf.updatedAt = new Date().toISOString();
        next.leaves.push(leaf);
      }
      let anchor: LeafAnchor | undefined;
      if (!draft.unbound) {
        const canvas = canvasOf(next, flowId);
        if (canvas) {
          const selection = draft.canvas!,
            node = canvas.nodes.find((n) => n.id === selection.nodeId);
          if (selection.nodeId && !node)
            throw new Error("原画布对象已删除，请重新选择。");
          if (node) {
            if (selection.fingerprint !== JSON.stringify(node.content))
              throw new Error("画布对象已改变，请重新选择。");
            if (
              selection.quote &&
              selection.start !== undefined &&
              selection.end !== undefined
            ) {
              node.content = bindCanvasText(
                node.content,
                selection.start,
                selection.end,
                anchorId,
              );
              anchor = {
                kind: "text",
                id: anchorId,
                quote: selection.quote,
                nodeId: node.id,
              };
            } else
              anchor = { kind: "object", elementId: node.id, nodeId: node.id };
          } else {
            const nodeId = uid("canvas-node");
            canvas.nodes.push({
              id: nodeId,
              ...selection.point,
              width: 240,
              height: 68,
              content: makeLeafAnchor(leaf.id, anchorId, leaf.title, refId),
            });
            anchor = { kind: "marker", elementId: anchorId, nodeId };
          }
        } else {
          atomicEdit.current = true;
          try {
            if (draft.text) {
              const result = editor.current!.addAnnotationAnchor(draft.text);
              setFlow(next, flowId, result.content);
              anchor = { kind: "text", id: result.id, quote: result.quote };
            } else if (draft.objectId) {
              if (!uniqueObject(beforeEditor!, draft.objectId))
                throw new Error("原对象已失效或不唯一。");
              anchor = { kind: "object", elementId: draft.objectId };
              setFlow(next, flowId, beforeEditor!);
            } else {
              if (!draft.point) throw new Error("原光标已失效，请重新选择。");
              setFlow(
                next,
                flowId,
                editor.current!.insertAtPoint(draft.point, [
                  makeLeafAnchor(leaf.id, anchorId, leaf.title, refId),
                ]),
              );
              anchor = { kind: "marker", elementId: anchorId };
            }
          } finally {
            atomicEdit.current = false;
          }
        }
      }
      if (anchor) {
        leaf.references = [
          ...leafReferences(leaf),
          {
            id: refId,
            sourceFlowId: flowId,
            anchor,
            createdAt: new Date().toISOString(),
          },
        ];
        const first = leaf.references[0];
        if (!first) throw new Error("引用事务未包含来源位置。");
        leaf.parentFlowId = first.sourceFlowId;
        leaf.anchor = clone(first.anchor);
        leaf.anchorElementId =
          first.anchor.kind === "text"
            ? first.anchor.id
            : first.anchor.elementId;
        if (leafAnchorState(next, leaf, leaf.references.at(-1)) !== "located")
          throw new Error("无法确认唯一的引用位置，已取消建立引用。");
      }
      const validated = validateDocument(next);
      book.mutate((d) => Object.assign(d, validated));
      setDialog(null);
      leafDraft.current = null;
      switchFlow(leaf.id);
      setReading(false);
      setComposeRequest((v) => v + 1);
    } catch (error) {
      if (beforeEditor && editor.current === draft.editor)
        editor.current?.setContent(beforeEditor);
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const unlinkLeaf = (leafId: string, referenceId: string) => {
    if (!canEditRef.current || !book.current.current) return;
    try {
      const next = unlinkLeafLocation(
        book.current.current,
        leafId,
        referenceId,
      );
      book.mutate((d) => Object.assign(d, next));
      syncEditor(next);
      notify("已解除引用，活页本内容保留。");
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const removeLeaf = () => {
    if (!canEditRef.current || !book.current.current || !deleteLeafId) return;
    try {
      const next = deleteLeafBook(book.current.current, deleteLeafId);
      book.mutate((d) => Object.assign(d, next));
      syncEditor(next);
      setDialog(null);
      setDeleteLeafId("");
      notify("已删除此活页本，其他活页本不受影响。可以撤销。");
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const convertNote = (id: string) => {
    if (!canEditRef.current || !book.current.current) return;
    try {
      const next = legacyAnnotationToLeaf(book.current.current, id);
      next.leaves.at(-1)!.title = "注释记录";
      book.mutate((d) => Object.assign(d, next));
      switchFlow(next.leaves.at(-1)!.id);
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const uploadImage = async (file: File) => {
    if (!canEditRef.current) return;
    const target = editor.current,
      token = gesture.current;
    if (file.size > 8 * 1024 * 1024) throw new Error("单张图片上限为 8 MiB。");
    if (!["image/png", "image/jpeg", "image/webp"].includes(file.type))
      throw new Error("请选择 PNG、JPEG 或 WebP 图片。");
    const data = await new Promise<string>((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(String(r.result));
      r.onerror = reject;
      r.readAsDataURL(file);
    });
    const image = new Image();
    image.src = data;
    await image.decode();
    if (
      !canEditRef.current ||
      editor.current !== target ||
      gesture.current !== token
    ) {
      notify("页面已切换，未插入图片。");
      return;
    }
    const maxWidth =
      ((paperSizes[activePage.paper][activePage.landscape ? 1 : 0] -
        activePage.margins[1] -
        activePage.margins[3]) *
        96) /
      25.4;
    const ratio = Math.min(
      1,
      maxWidth / image.naturalWidth,
      650 / image.naturalHeight,
    );
    editor.current?.insert([
      {
        id: uid("image"),
        type: "image",
        value: data,
        width: image.naturalWidth * ratio,
        height: image.naturalHeight * ratio,
        imgDisplay: "inline",
        hint: file.name,
      },
    ]);
  };
  const nativeOpen = () =>
    void run(async () => {
      if (!full) return;
      const selected = await book.chooseNativeImport();
      if (!selected) return;
      if (selected.bytes.byteLength > 32 * 1024 * 1024)
        throw new Error("原生文档导入上限为 32 MiB。");
      await book.importNativeCopy(selected.bytes, selected.displayName);
      setFlowId("main");
      setReading(false);
      setSurface("editor");
    });
  const chosenSemantic = semanticOf(selectedObject ?? undefined),
    chosenSymbol = symbolOf(selectedObject ?? undefined);
  const documentAnchorIds = new Set<string>();
  if (activeDoc)
    for (const f of [
      activeDoc.content,
      ...activeDoc.leaves.map((l) => l.content),
    ])
      walkElements(f.main, (e) => {
        if (e.id) documentAnchorIds.add(e.id);
        const leaf = leafOf(e);
        if (leaf) documentAnchorIds.add(leaf.anchorId);
      });
  const showSnapshot = () =>
    void run(async () => {
      await book.flush();
      const d = book.current.current!;
      setSnapshotText(JSON.stringify(getFullSnapshot(d, d.revision), null, 2));
      setProjectionJson(JSON.stringify(naturalLanguageProjection(d), null, 2));
      setProjectedText(projectionText(d, flowId));
      setSnapshotRevision(d.revision);
      setSnapshotTab("raw");
      setDialog("snapshot");
    });

  const insertCommand = (
    kind:
      | "table"
      | "image"
      | "symbol"
      | "semantic"
      | "leaf"
      | "ink"
      | "page-break",
  ) => {
    if (!canEditRef.current) return;
    if (kind === "image") imageInput.current?.click();
    else if (kind === "symbol") {
      setSymbolDefinition("");
      setGraphicSymbol(false);
      setDialog("symbol");
    } else if (kind === "semantic") openSemantic("insert");
    else if (kind === "leaf") beginLeaf();
    else if (kind === "ink") openInk();
    else if (kind === "page-break") format("pageBreak");
    else setDialog(kind);
  };
  const beginTemplate = () => {
    if (isCanvas) {
      notify("无限画布使用独立官方模板，不保存为物理页模板。");
      return;
    }
    try {
      const pages = editor.current?.readPhysicalPages();
      if (!pages?.length) return;
      setTemplateCapture(pages);
      setTemplatePages(Math.min(pages.length, 2));
      setCurrentTemplateName(
        `${activeLeaf?.title || activeDoc?.title || "文档"}模板`,
      );
      setDialog("save-template");
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const appendTemplatePages = () => {
    if (!canEdit || isCanvas) return;
    try {
      const pages = stampPageUnit(pageUnit);
      const hasUnit =
        flowId === "main" ? !!activeDoc?.pageUnit : !!activeLeaf?.pageUnit;
      if (!hasUnit)
        for (const page of pages) {
          page.header = clone(activeFlow.header);
          page.footer = clone(activeFlow.footer);
        }
      editor.current?.appendPhysicalPages(pages);
      notify(
        `已新增 ${pages.length} 页${pageUnit.name === "空白页" ? "空白页" : "模板页组"}。`,
      );
    } catch (error) {
      notify(error instanceof Error ? error.message : String(error));
    }
  };
  const savePageTemplate = () =>
    void runEdit(async () => {
      if (!currentTemplateName.trim() || hasTemplateLeafRefs || busy) return;
      setBusy(true);
      try {
        const ids = collectDocumentAnnotationIds(book.current.current!);
        const pages = Array.from({ length: templatePages }, (_, index) =>
          withoutAnnotationAnchors(
            templateCapture[index] ?? {
              header: clone(activeFlow.header),
              main: [],
              footer: clone(activeFlow.footer),
            },
            ids,
          ),
        );
        const id = uid("template"),
          unit = {
            version: 1 as const,
            name: currentTemplateName.trim(),
            sourceId: id,
            pages,
          };
        await book.saveTemplate({
          id,
          name: unit.name,
          page: clone(activePage),
          content: combinePageUnit(pages),
          unit,
          createdAt: new Date().toISOString(),
        });
        book.mutate((d) => {
          if (flowId === "main") d.pageUnit = clone(unit);
          else d.leaves.find((l) => l.id === flowId)!.pageUnit = clone(unit);
        });
        setDialog(null);
        notify(`已保存 ${pages.length} 页模板，新增下一页将使用这一页组。`);
      } finally {
        setBusy(false);
      }
    });
  const locateHeading = (id: string) => {
    if (reading) {
      const index = outline.findIndex((x) => x.id === id);
      stage.current
        ?.querySelectorAll("h1,h2,h3,h4,h5,h6")
        [index]?.scrollIntoView({ block: "start" });
    } else editor.current?.locateHeading(id);
    if (narrow) setSidebar(false);
  };
  const navigateMatch = (step: number) => {
    step < 0 ? editor.current?.previousMatch() : editor.current?.nextMatch();
  };
  const noteState = (note: DocumentNote) =>
    note.anchor && activeDoc
      ? anchorState(flowOf(activeDoc, note.flowId), note.anchor.id)
      : "missing";
  const bindAnnotation = () => {
    if (!canEditRef.current || !editor.current || !book.current.current)
      return null;
    try {
      const selection = editor.current.captureAnnotationSelection();
      if (!selection) {
        notify("请先选择正文文字；跨单元格、页眉页脚暂不支持定位注释。");
        return null;
      }
      if (selection.quote.length > 4000) {
        notify("一次最多绑定 4000 个字符，请缩小文字选区。");
        return null;
      }
      annotationDraft.current = {
        editor: editor.current,
        docId: book.current.current.id,
        flowId,
        selection,
      };
      return selection.quote;
    } catch (err) {
      notify(err instanceof Error ? err.message : String(err));
      return null;
    }
  };
  const createNote = (
    kind: DocumentNote["kind"],
    text: string,
    bindSelection: boolean,
  ) => {
    const doc = book.current.current;
    if (!canEditRef.current || !doc || !text.trim() || text.length > 20000)
      return false;
    if ((doc.notes?.length || 0) >= 1000) {
      notify("每份文档最多保存 1000 条记录。");
      return false;
    }
    const now = new Date().toISOString(),
      note: DocumentNote = {
        id: uid("note"),
        kind,
        text,
        createdAt: now,
        updatedAt: now,
        flowId,
      };
    let anchored: FlowData | undefined;
    try {
      if (kind === "annotation") {
        const draft = annotationDraft.current;
        if (
          !bindSelection ||
          !draft ||
          draft.docId !== doc.id ||
          draft.flowId !== flowId ||
          draft.editor !== editor.current
        ) {
          notify("选区所属文档已改变，请重新绑定文字；草稿仍保留。");
          return false;
        }
        atomicEdit.current = true;
        try {
          const result = draft.editor.addAnnotationAnchor(draft.selection);
          note.anchor = { id: result.id, quote: result.quote };
          anchored = result.content;
        } finally {
          atomicEdit.current = false;
        }
      }
      book.mutate((d) => {
        if (anchored) setFlow(d, flowId, anchored);
        if (!d.notes) d.notes = [];
        d.notes.push(note);
      });
      annotationDraft.current = null;
      return true;
    } catch (err) {
      notify(err instanceof Error ? err.message : String(err));
      return false;
    }
  };
  const updateNote = (
    id: string,
    patch: Partial<Pick<DocumentNote, "text" | "resolved">>,
  ) => {
    if (
      !canEditRef.current ||
      (patch.text !== undefined &&
        (!patch.text.trim() || patch.text.length > 20000))
    )
      return;
    book.mutate((d) => {
      const note = d.notes?.find((n) => n.id === id);
      if (note)
        Object.assign(note, patch, { updatedAt: new Date().toISOString() });
    });
  };
  const deleteNote = (id: string) => {
    if (!canEditRef.current) return;
    book.mutate((d) => {
      const note = d.notes?.find((n) => n.id === id);
      if (d.notes) d.notes = d.notes.filter((n) => n.id !== id);
      if (
        note?.anchor &&
        !collectDocumentAnnotationIds(d).includes(note.anchor.id)
      ) {
        d.content = withoutAnnotationAnchors(d.content, [note.anchor.id]);
        for (const leaf of d.leaves)
          leaf.content = withoutAnnotationAnchors(leaf.content, [
            note.anchor.id,
          ]);
        for (const item of [d, ...d.leaves])
          if (item.canvas)
            item.canvas.nodes = item.canvas.nodes.flatMap((node) => {
              const content = withoutAnnotationAnchors(
                { header: [], main: [node.content], footer: [] },
                [note.anchor!.id],
              ).main[0];
              return content ? [{ ...node, content }] : [];
            });
      }
    });
    if (book.current.current)
      editor.current?.setContent(flowOf(book.current.current, flowId));
  };
  const locateInCurrentFlow = (note: DocumentNote) => {
    if (!note.anchor) return;
    if (!editor.current?.locateAnnotation(note.anchor.id))
      notify("原文位置已失效或不唯一，记录仍保留。");
  };
  const locateNote = (id: string) => {
    const note = activeDoc?.notes?.find((n) => n.id === id);
    if (!note?.anchor) return;
    if (noteState(note) !== "located") {
      notify("原文位置已失效或不唯一，不会按相同文字猜测定位。");
      return;
    }
    if (narrow) setInspector(false);
    if (note.flowId !== flowId) {
      pendingLocate.current = { noteId: note.id };
      switchFlow(note.flowId);
    } else locateInCurrentFlow(note);
  };
  const locateLeafHere = (reference: LeafReferenceLocation) => {
    const doc = bookRef.current.current.current;
    if (!doc) return;
    const anchor = reference.anchor,
      canvas = canvasOf(doc, reference.sourceFlowId);
    if (canvas) {
      const node = canvas.nodes.find(
        (n) =>
          n.id === anchor.nodeId ||
          (anchor.kind !== "text" &&
            (n.id === anchor.elementId || n.content.id === anchor.elementId)),
      );
      if (!node) {
        notify("画布位置不可用，活页本仍保留。");
        return;
      }
      setCanvasLocate({
        token: Date.now(),
        nodeId: node.id,
        ...(anchor.kind === "text" ? { anchorId: anchor.id } : {}),
      });
    } else if (anchor.kind === "text")
      locateInCurrentFlow({
        id: "location",
        kind: "annotation",
        text: "",
        createdAt: "",
        updatedAt: "",
        flowId: reference.sourceFlowId,
        anchor: { id: anchor.id, quote: anchor.quote },
      });
    else if (!editor.current?.locateElement(anchor.elementId))
      notify("此位置已保存，但当前引擎不支持定位该对象类型。");
  };
  const locateLeaf = (leaf: LeafDocument, reference: LeafReferenceLocation) => {
    if (
      !activeDoc ||
      leafAnchorState(activeDoc, leaf, reference) !== "located"
    ) {
      notify("引用位置失效或不唯一，不会按相同文字猜测。");
      return;
    }
    if (narrow) setInspector(false);
    if (reference.sourceFlowId !== flowId) {
      pendingLocate.current = { leafId: leaf.id, referenceId: reference.id };
      switchFlow(reference.sourceFlowId);
    } else locateLeafHere(reference);
  };
  const locateCallbacks = useRef({ locateLeafHere, locateInCurrentFlow });
  locateCallbacks.current = { locateLeafHere, locateInCurrentFlow };
  useEffect(() => {
    const target = pendingLocate.current;
    if (!target) return;
    const note = activeDoc?.notes?.find((n) => n.id === target.noteId);
    const leaf = activeDoc?.leaves.find((l) => l.id === target.leafId),
      reference =
        leaf && leafReferences(leaf).find((r) => r.id === target.referenceId);
    if (note?.flowId !== flowId && reference?.sourceFlowId !== flowId) {
      pendingLocate.current = null;
      return;
    }
    const frame = requestAnimationFrame(() => {
      pendingLocate.current = null;
      if (reference) locateCallbacks.current.locateLeafHere(reference);
      else if (note) locateCallbacks.current.locateInCurrentFlow(note);
    });
    return () => cancelAnimationFrame(frame);
  }, [activeDoc, flowId]);
  const toggleSidebar = () => {
    setSidebar((v) => !v);
    if (narrow) setInspector(false);
  };
  const toggleNotes = () => {
    setInspector((v) => !v);
    if (narrow) setSidebar(false);
  };
  const openProperties = () => {
    setPanel("document");
    setDialog("properties");
  };
  const requestAnnotation = () => {
    setInspector(true);
    if (narrow) setSidebar(false);
    setComposeRequest((v) => v + 1);
    beginLeaf();
  };
  useEffect(() => {
    editor.current?.find(query);
  }, [query]);
  useEffect(() => {
    if (showFind && (full || transientFind) && !isCanvas)
      findInput.current?.focus();
  }, [showFind, full, transientFind, isCanvas]);

  if (!activeDoc)
    return (
      <div className={`app office-workspace notebook-${presentation}`}>
        {full && (
          <NotebookFileBar title="笔记本" home={surface !== "review"} onLibrary={() => setSurface("library")} onImportFile={onImportFile}
            actions={[{ icon: ClipboardCheck, label: "设计审查", onClick: () => setSurface("review") }]} />
        )}
        <main className="workspace">
        {full && surface === "review" ? (
          <NotebookDesignReview
            viewOwner={viewOwner}
            current={<ProductionReview document={null} sourceLabel="未绑定文档" capabilities={null} saveLabel={saveLabel} />}
          />
        ) : (
          full ? <LibrarySurface className="notebook-empty-library" docs={book.docs} officeDocs={book.officeDocs}
            loading={book.saveState === "loading"}
            notice={<>{book.error && <p role="alert">{book.error}</p>}{toast && <p role="alert">{toast}</p>}</>}
            officeRecovery={<OfficeRecoveryList drafts={book.officeRecoveryDrafts} disabled={book.transitioning} onRecover={book.recoverDraft} />}
            templates={book.templates} templateWarnings={book.templateWarnings} templatesLoading={book.templatesLoading}
            onRetryTemplates={() => void run(book.refreshTemplates)} onOpenDoc={changeDoc}
            onNew={(templateId) => void run(async () => {
              if (templateId === "official.infinite-canvas") await book.add("无限画布", undefined, undefined, undefined, "canvas");
              else {
                const template = book.templates.find((item) => item.id === templateId);
                await book.add("未命名文档", template?.content, template?.page, template);
              }
            })}
            {...(book.officeAvailable ? { onNewOffice: (kind: "workbook" | "deck") => void run(() => book.addOffice(kind, kind === "workbook" ? "新工作簿" : "新演示文稿")) } : {})}
            onImportFile={onImportFile} onOpenSnapshot={nativeOpen} onOpenOriginalSource={() => void run(book.openOriginalSource)} openingOriginalSource={book.openingOriginalSource}
            onReviewFormats={() => setSurface("review")} reviewLabel="设计审查" canSaveTemplate={false} />
          : <section className="notebook-empty-projection" aria-label="笔记本文档库">
            <p role={book.error ? "alert" : "status"}>{book.error || (book.saveState === "loading" ? "正在打开本机文档库…" : "尚未绑定可呈现的文档。")}</p>
            {toast && <p role="alert">{toast}</p>}
          </section>
        )}
        </main>
      </div>
    );

  const propertyPanel = (
    <div className="document-properties">
      {activeLeaf && (
        <label className="field-label leaf-title-field">
          活页本名称
          <input
            aria-label="活页本名称"
            readOnly={!canModifyDocument}
            maxLength={200}
            value={activeLeaf.title}
            onChange={(e) => {
              if (canModifyDocument)
                book.mutate((d) => {
                  d.leaves.find((l) => l.id === flowId)!.title = e.target.value;
                }, `rename:${flowId}`);
            }}
          />
        </label>
      )}
      <div className="inspector-tabs">
        <button
          type="button"
          onClick={() => setPanel("document")}
          className={panel === "document" ? "active" : ""}
        >
          文档
        </button>
        <button
          type="button"
          onClick={() => setPanel("object")}
          className={panel === "object" ? "active" : ""}
        >
          对象
        </button>
        <button
          type="button"
          onClick={() => setPanel("structure")}
          className={panel === "structure" ? "active" : ""}
        >
          结构
        </button>
      </div>

      <fieldset
        className="inspector-content"
        disabled={panel === "document" ? !canModifyDocument : !canEdit}
      >
        {panel === "document" && (
          <div className="inspector-section">
            <label className="field-label">
              文档名称
              <input
                aria-label="文档名称"
                maxLength={200}
                readOnly={!canModifyDocument}
                value={activeDoc.title}
                onChange={(e) => {
                  if (canModifyDocument)
                    book.mutate((d) => {
                      d.title = e.target.value;
                    }, "rename");
                }}
              />
            </label>
            <h3>当前页面</h3>
            <dl className="property-list">
              <dt>格式</dt>
              <dd>.ycnote · 原生文档</dd>
              <dt>保存目标</dt>
              <dd>
                {book.source?.kind === "original_file"
                  ? "同一授权原文件"
                  : "本机身份作用域文档库"}
              </dd>
              <dt>保存基线</dt>
              <dd>r{activeDoc.revision}</dd>
              <dt>纸张</dt>
              <dd>
                {activePage.paper} · {activePage.landscape ? "横向" : "纵向"}
              </dd>
              <dt>页边距</dt>
              <dd>{activePage.margins.join(" / ")} mm</dd>
              <dt>当前内容</dt>
              <dd>{activeLeaf?.title || "主文档"}</dd>
              <dt>记录</dt>
              <dd>{activeDoc.notes?.length || 0} 条日志、评论和注释</dd>
              <dt>本机状态</dt>
              <dd>
                {saveLabel} · r{activeDoc.revision}
              </dd>
              <dt>模板来源</dt>
              <dd>{activeDoc.templateStamp?.name || "空白文档"}</dd>
              <dt>编辑状态</dt>
              <dd>
                {canModifyDocument ? "可以编辑" : readOnlyReason || "只读"}
              </dd>
            </dl>
            <button
              type="button"
              className="text-action"
              onClick={() => setDialog("page")}
            >
              <Settings2 size={15} />
              页面设置
            </button>
            <button
              type="button"
              className="text-action"
              onClick={beginTemplate}
            >
              <LayoutTemplate size={15} />
              保存为内容模板
            </button>
          </div>
        )}
        {panel === "object" && (
          <>
            {selectedObject ? (
              <>
                <div className="inspector-section">
                  <h3>
                    {chosenSemantic
                      ? "语义块"
                      : chosenSymbol
                        ? "图形符号"
                        : "图片"}
                  </h3>
                  <div className="object-preview">
                    <img
                      src={selectedObject.value}
                      alt={String(selectedObject.hint || "所选对象")}
                    />
                  </div>
                  {chosenSemantic && (
                    <>
                      <div className="field-label">实际输出</div>
                      <pre className="actual-output">
                        {chosenSemantic.output || "（输出为空）"}
                      </pre>
                      <CommandButton
                        icon={Pencil}
                        onClick={() => openSemantic("replace")}
                        disabled={!moduleEnabled}
                      >
                        编辑语义块
                      </CommandButton>
                      <p className="subtle-meta">
                        保留 {chosenSemantic.children.length} 个源元素
                      </p>
                    </>
                  )}
                  {chosenSymbol && (
                    <>
                      <div className="field-label">私人定义</div>
                      <p className="actual-output">
                        {chosenSymbol.definition || "未定义"}
                      </p>
                      <CommandButton
                        icon={Pencil}
                        onClick={() => {
                          setSymbol(chosenSymbol.symbol);
                          setSymbolDefinition(chosenSymbol.definition);
                          setGraphicSymbol(true);
                          setDialog("symbol-edit");
                        }}
                      >
                        编辑定义
                      </CommandButton>
                    </>
                  )}
                </div>
                <div className="inspector-section">
                  <h3>排版</h3>
                  <div className="segmented full">
                    <button
                      type="button"
                      className={
                        selectedObject.imgDisplay !== "block" ? "active" : ""
                      }
                      onClick={() =>
                        replaceObjects(
                          [selectedObject.id!],
                          [{ ...selectedObject, imgDisplay: "inline" }],
                        )
                      }
                    >
                      行内
                    </button>
                    <button
                      type="button"
                      className={
                        selectedObject.imgDisplay === "block" ? "active" : ""
                      }
                      onClick={() =>
                        replaceObjects(
                          [selectedObject.id!],
                          [{ ...selectedObject, imgDisplay: "block" }],
                        )
                      }
                    >
                      整行
                    </button>
                  </div>
                  <label className="number-field">
                    宽度
                    <input
                      type="number"
                      min="24"
                      max={Math.floor(contentWidth)}
                      value={Math.round(Number(selectedObject.width) || 100)}
                      onChange={(e) => {
                        const w = Math.max(
                          24,
                          Math.min(contentWidth, Number(e.target.value) || 24),
                        );
                        const ratio = w / Number(selectedObject.width);
                        replaceObjects(
                          [selectedObject.id!],
                          [
                            {
                              ...selectedObject,
                              width: w,
                              height: Number(selectedObject.height) * ratio,
                            },
                          ],
                        );
                      }}
                    />
                    <span>px</span>
                  </label>
                </div>
                <div className="inspector-section object-actions">
                  {chosenSemantic && (
                    <>
                      <button
                        type="button"
                        onClick={() =>
                          replaceObjects(
                            [selectedObject.id!],
                            [{ value: chosenSemantic.output }],
                          )
                        }
                      >
                        <TextCursorInput size={16} />
                        展开为普通文本
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          const visual = clone(selectedObject);
                          delete visual.extension;
                          visual.hint = chosenSemantic.title;
                          replaceObjects([selectedObject.id!], [visual]);
                        }}
                      >
                        <ImagePlus size={16} />
                        保留为普通图形
                      </button>
                      <button
                        type="button"
                        disabled={!chosenSemantic.children.length}
                        onClick={() =>
                          replaceObjects(
                            [selectedObject.id!],
                            chosenSemantic.children,
                          )
                        }
                      >
                        <UnfoldVertical size={16} />
                        恢复原始子元素
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      editor.current?.insert([duplicateObject(selectedObject)]);
                    }}
                  >
                    <Copy size={16} />
                    复制一份
                  </button>
                  <button
                    type="button"
                    className="danger"
                    onClick={() => replaceObjects([selectedObject.id!], [])}
                  >
                    <Trash2 size={16} />
                    删除对象
                  </button>
                </div>
              </>
            ) : (
              <div className="empty-inspector">
                <Shapes size={30} />
                <p>尚未选择对象</p>
                <button
                  type="button"
                  className="text-action"
                  onClick={() => openSemantic("range")}
                  disabled={!moduleEnabled}
                >
                  将文字选区设为语义块
                </button>
              </div>
            )}
          </>
        )}
        {panel === "structure" && (
          <>
            <div className="inspector-section">
              <div className="section-heading">
                <h3>当前正文对象</h3>
                <span>{objects.length}</span>
              </div>
              <div className="object-list">
                {objects.map((el, index) => (
                  <label
                    key={el.id || index}
                    className={
                      checkedObjects.includes(el.id || "") ? "selected" : ""
                    }
                  >
                    <input
                      type="checkbox"
                      aria-label={`选择对象 ${semanticOf(el)?.title || symbolOf(el)?.symbol || String(el.hint || "图片")}`}
                      onClick={(e) => {
                        if (e.shiftKey && lastChecked.current !== null) {
                          e.preventDefault();
                          const a = Math.min(index, lastChecked.current),
                            b = Math.max(index, lastChecked.current);
                          setCheckedObjects(
                            objects
                              .slice(a, b + 1)
                              .map((x) => x.id!)
                              .filter(Boolean),
                          );
                        }
                        lastChecked.current = index;
                      }}
                      checked={checkedObjects.includes(el.id || "")}
                      onChange={(e) =>
                        setCheckedObjects((prev) =>
                          e.target.checked
                            ? [...new Set([...prev, el.id!])]
                            : prev.filter((x) => x !== el.id),
                        )
                      }
                    />
                    <img src={el.value} alt="" />
                    <button
                      type="button"
                      onClick={(e) => {
                        e.preventDefault();
                        setSelectedObject(el);
                        setPanel("object");
                      }}
                    >
                      {semanticOf(el)?.title ||
                        symbolOf(el)?.symbol ||
                        String(el.hint || "图片")}
                    </button>
                  </label>
                ))}
              </div>
              <CommandButton
                icon={Shapes}
                disabled={!checkedObjects.length || !moduleEnabled}
                onClick={() => openSemantic("objects")}
              >
                包装所选对象（{checkedObjects.length}）
              </CommandButton>
            </div>
            <div className="inspector-section">
              <h3>文字范围</h3>
              <p className="selected-text">
                {status.selectionText || "未选择文字"}
              </p>
              <CommandButton
                icon={Braces}
                disabled={!moduleEnabled}
                onClick={() => openSemantic("range")}
              >
                将选区设为语义块
              </CommandButton>
            </div>
          </>
        )}
      </fieldset>
    </div>
  );
  const projectionZoomControls = !isCanvas && (
    <div className="notebook-projection-zoom" role="group" aria-label="文档缩放">
      <IconButton
        icon={ZoomOut}
        label="缩小纸张"
        disabled={zoom <= 0.3}
        onClick={() => adjustDocumentZoom(-0.1)}
      />
      <IconButton
        icon={ZoomIn}
        label="放大纸张"
        disabled={zoom >= 1.5}
        onClick={() => adjustDocumentZoom(0.1)}
      />
      <IconButton
        icon={Maximize2}
        label="适合整页"
        active={fit === "page"}
        onClick={() => setFit("page")}
      />
      <IconButton
        icon={Columns3}
        label="适合页面宽度"
        active={fit === "width"}
        onClick={() => setFit("width")}
      />
    </div>
  );
  return (
    <div
      className={`app office-workspace notebook-${presentation} ${book.transitioning ? "is-transitioning" : ""}`}
    >
      {full && (
        <NotebookFileBar title={surface === "library" ? "笔记本" : activeDoc.title} kind={isCanvas ? "canvas" : "document"}
          home={surface === "library"} onLibrary={() => { book.showLibrary(); setSurface("library"); }}
          onImportFile={onImportFile}
          actions={[
            { icon: FileText, label: "返回当前文档", onClick: () => { book.restoreCurrentBinding(); setSurface("editor"); } },
            { icon: Settings2, label: "文档属性", onClick: openProperties },
            { icon: Download, label: "导出文档", onClick: () => setDialog("export") },
            { icon: Settings2, label: "设置", onClick: () => setDialog("settings") },
            { icon: ClipboardCheck, label: "设计审查", onClick: () => setSurface("review") },
          ]}>
            <span className={`save-indicator ${book.saveState}`} role="status">
              {saveLabel}
            </span>
            <IconButton
              icon={Save}
              label="保存文档"
              disabled={!canSave}
              onClick={() => void run(() => book.flush())}
            />
        </NotebookFileBar>
      )}
      <main className="workspace">
        <section
          className="editor-workspace"
          hidden={full && surface !== "editor"}
          aria-label="当前文档工作区"
        >
          {full && !isCanvas && (
            <DocumentRibbon
              onLibrary={() => { book.showLibrary(); setSurface("library"); }}
              onAppendPage={appendTemplatePages}
              appendPageTitle={`另起新页，追加 ${pageUnit.pages.length} 页${pageUnit.name}`}
              status={status}
              canEdit={canEdit}
              reason={readOnlyReason}
              canUndo={book.canUndo}
              canRedo={book.canRedo}
              moduleEnabled={moduleEnabled}
              page={activePage}
              onFormat={format}
              onUndo={undo}
              onRedo={redo}
              onInsert={insertCommand}
              onPageChange={editPage}
              onPageSettings={() => setDialog("page")}
              onSaveTemplate={beginTemplate}
              showFind={showFind}
              onToggleFind={() => setShowFind((v) => !v)}
              sidebar={sidebar}
              inspector={inspector}
              onToggleSidebar={toggleSidebar}
              onToggleInspector={toggleNotes}
              reading={reading}
              onReadingChange={setReading}
              zoom={zoom}
              onZoom={setDocumentZoom}
              onFit={() => setFit("page")}
              onFitWidth={() => setFit("width")}
              collapsed={ribbonCollapsed}
              onCollapsedChange={(value) => {
                setRibbonCollapsed(value);
              }}
              onProperties={openProperties}
              onAnnotate={requestAnnotation}
              onInspect={showSnapshot}
            />
          )}
          {showFind && (full || transientFind) && !isCanvas && (
            <div className="find-bar">
              <Search size={16} />
              <input
                ref={findInput}
                aria-label="查找文字"
                placeholder="查找"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
              <IconButton
                icon={ChevronLeft}
                label="上一个匹配"
                onClick={() => navigateMatch(-1)}
              />
              <IconButton
                icon={ChevronRight}
                label="下一个匹配"
                onClick={() => navigateMatch(1)}
              />
              {full && !reading && (
                <>
                  <input
                    aria-label="替换文字"
                    placeholder="替换为"
                    disabled={!canEdit}
                    value={replacement}
                    onChange={(e) => setReplacement(e.target.value)}
                  />
                  <button
                    type="button"
                    disabled={!canEdit}
                    onClick={() => editor.current?.replaceMatch(replacement)}
                  >
                    替换
                  </button>
                  <button
                    type="button"
                    disabled={!canEdit}
                    onClick={() =>
                      editor.current?.replaceMatch(replacement, true)
                    }
                  >
                    全部替换
                  </button>
                </>
              )}
              <IconButton
                icon={X}
                label="关闭查找"
                onClick={() => {
                  setShowFind(false);
                  setTransientFind(false);
                  setQuery("");
                  editor.current?.find("");
                }}
              />
            </div>
          )}
          <div
            className={`document-body ${full && sidebar ? "" : "navigation-hidden"} ${full && inspector ? "" : "notes-hidden"}`}
          >
            {full && sidebar && (
              <DocumentNavigation
                title={activeDoc.title}
                activeFlowTitle={activeLeaf?.title || "主文档"}
                flowId={flowId}
                outline={isCanvas ? [] : outline}
                leaves={activeDoc.leaves}
                anchorIds={documentAnchorIds}
                canEdit={canEdit}
                onHeading={locateHeading}
                onFlow={(id) => {
                  switchFlow(id);
                  if (narrow) setSidebar(false);
                }}
                onAddLeaf={() => beginLeaf("new", true)}
                onDeleteLeaf={(id) => {
                  setDeleteLeafId(id);
                  setDialog("delete-leaf");
                }}
                onClose={() => {
                  setSidebar(false);
                }}
              />
            )}
            <div className="document-canvas-area">
              {presentation === "read" &&
                (!isCanvas || (readingNavigation && flowTrail.length > 0)) && (
                  <div className="notebook-read-tools">
                    {readingNavigation && flowTrail.length > 0 && (
                      <button
                        type="button"
                        className="notebook-reading-return"
                        onClick={() => {
                          const target = flowTrail.at(-1)!;
                          if (surfaceOf(activeDoc, target)) {
                            setFlowTrail((items) => items.slice(0, -1));
                            setFlowId(target);
                          } else notify("返回位置已不可用，当前内容保留。");
                          setReadingNavigation(false);
                        }}
                      >
                        <ChevronLeft size={16} />
                        返回来源
                      </button>
                    )}
                    {projectionZoomControls}
                  </div>
                )}
              {presentation === "quick" && (
                <div className="notebook-quick-save notebook-projection-tools">
                  {projectionZoomControls}
                  <div className="notebook-save-controls">
                    <CommandButton
                      icon={Save}
                      primary
                      disabled={!canSave}
                      onClick={() => void run(() => book.flush())}
                    >
                      保存
                    </CommandButton>
                    <span
                      className={`save-indicator ${book.saveState}`}
                      role="status"
                    >
                      {saveLabel}
                    </span>
                  </div>
                </div>
              )}
              {full && (
                <div className="flow-bar">
                  <div className="flow-breadcrumb">
                    <IconButton
                      icon={sidebar ? PanelLeftClose : PanelLeftOpen}
                      label={sidebar ? "收起文档导航" : "展开文档导航"}
                      active={sidebar}
                      onClick={toggleSidebar}
                    />
                    <span
                      className="flow-document-title"
                      title={activeDoc.title}
                    >
                      {activeDoc.title}
                    </span>
                    <button
                      type="button"
                      onClick={() => switchFlow("main")}
                      className={flowId === "main" ? "active" : ""}
                    >
                      {activeDoc.kind === "canvas" ? "主画布" : "主文档"}
                    </button>
                    {activeLeaf && (
                      <>
                        <ChevronRight size={14} />
                        <span className="leaf-label">{activeLeaf.title}</span>
                        <span className="quiet-tag">活页本</span>
                      </>
                    )}
                  </div>
                  <div className="flow-actions">
                    {isCanvas ? (
                      <span className="page-total">独立画布</span>
                    ) : flowId === "main" ? (
                      <span className="page-total">{status.pages} 页</span>
                    ) : (
                      <span className="page-total">
                        {status.pages} 张纸 · 不计主页码
                      </span>
                    )}
                    <IconButton
                      icon={inspector ? PanelRightClose : PanelRightOpen}
                      label={inspector ? "收起日志与注释" : "展开日志与注释"}
                      active={inspector}
                      onClick={toggleNotes}
                    />
                  </div>
                </div>
              )}
              {presentation !== "read" && book.error && (
                <section className="notebook-recovery" role="alert">
                  <header>
                    <AlertCircle size={18} />
                    <strong>
                      {book.saveState === "conflict"
                        ? "保存冲突，当前草稿已保留"
                        : "保存失败，当前草稿已保留"}
                    </strong>
                  </header>
                  <p>{book.error}</p>
                  <div className="notebook-conflict-columns">
                    <section>
                      <h3>当前草稿</h3>
                      <pre>
                        {projectionText(activeDoc, flowId) ||
                          "（正文为空，完整对象仍保留）"}
                      </pre>
                    </section>
                    <section>
                      <h3>源内容比较</h3>
                      {conflictComparison?.documentId === activeDoc.id &&
                      conflictComparison.document ? (
                        <>
                          <p>
                            读取基线 r{conflictComparison.document.revision}
                          </p>
                          <pre>
                            {surfaceOf(conflictComparison.document, flowId)
                              ? projectionText(
                                  conflictComparison.document,
                                  flowId,
                                )
                              : "当前表面不在已读取的源版本中。"}
                          </pre>
                        </>
                      ) : (
                        <p>
                          尚未读取源版本；读取比较不会覆盖草稿或改变保存基线。
                        </p>
                      )}
                      <button
                        type="button"
                        className="command-button"
                        disabled={comparisonLoading}
                        onClick={() =>
                          void run(async () => {
                            setComparisonLoading(true);
                            try {
                              setConflictComparison({
                                documentId: activeDoc.id,
                                document: await book.readConflictBaseline(),
                              });
                            } finally {
                              setComparisonLoading(false);
                            }
                          })
                        }
                      >
                        {comparisonLoading ? "读取中" : "读取源版本比较"}
                      </button>
                    </section>
                  </div>
                  <div className="notebook-export-actions">
                    <button
                      type="button"
                      className="command-button"
                      onClick={() =>
                        void run(async () => {
                          await book.addCopy(
                            book.current.current!,
                            `${book.current.current!.title}（恢复副本）`,
                          );
                          setFlowId("main");
                          setSelectedObject(null);
                          setFieldSession(null);
                        })
                      }
                    >
                      <Copy size={16} />
                      另存草稿副本
                    </button>
                    {book.saveState === "error" && (
                      <button
                        type="button"
                        className="command-button"
                        onClick={() => void run(() => book.flush())}
                      >
                        <Save size={16} />
                        重试保存
                      </button>
                    )}
                  </div>
                </section>
              )}
              <div
                hidden={isCanvas}
                ref={stage}
                onScroll={(event) =>
                  viewOwner.setViewState({
                    ...viewOwner.getViewState<Record<string, unknown>>(),
                    [`viewport:${activeDoc.id}:${flowId}`]: {
                      top: event.currentTarget.scrollTop,
                      left: event.currentTarget.scrollLeft,
                    },
                  })
                }
                className={`document-stage ${reading ? "is-reading" : ""}`}
              >
                <div className="engine-mount" ref={container} />

                {full && chosenSemantic && !dialog && !isCanvas && (
                  <section
                    className="semantic-output-peek"
                    aria-label="语义块实际输出"
                  >
                    <header>
                      <Shapes size={16} />
                      <strong>{chosenSemantic.title}</strong>
                      <IconButton
                        icon={X}
                        label="关闭语义输出"
                        onClick={() => setSelectedObject(null)}
                      />
                    </header>
                    <pre>
                      {elementText([selectedObject!]) || "（输出为空）"}
                    </pre>
                    <footer>
                      <CommandButton
                        icon={Pencil}
                        disabled={!canEdit || !moduleEnabled}
                        onClick={() => openSemantic("replace")}
                      >
                        编辑语义块
                      </CommandButton>
                    </footer>
                  </section>
                )}
              </div>
              <div className="canvas-host" hidden={!isCanvas}>
                {isCanvas && (
                  <CanvasWorkspace
                    {...(canvasDrafts[`${activeDoc.id}:${flowId}`]
                      ? {
                          initialDraft:
                            canvasDrafts[`${activeDoc.id}:${flowId}`]!,
                        }
                      : {})}
                    onDraftChange={(draft) => {
                      canvasDrafts[`${activeDoc.id}:${flowId}`] = draft;
                    }}
                    interactionState={canvasInteraction}
                    presentation={reading ? "read" : presentation}
                    key={`${activeDoc.id}:${flowId}`}
                    nodes={activeCanvas?.nodes || []}
                    canEdit={canEdit}
                    canUndo={book.canUndo}
                    canRedo={book.canRedo}
                    annotationIds={collectDocumentAnnotationIds(activeDoc)}
                    locateRequest={canvasLocate}
                    onChange={(nodes, group) => {
                      if (canEdit)
                        book.mutate((d) => {
                          const canvas = canvasOf(d, flowId);
                          if (canvas) canvas.nodes = nodes;
                        }, group);
                    }}
                    onSemantic={openCanvasSemantic}
                    onInk={(node) => openInk(node?.content, node?.id)}
                    onSelectionChange={(selection) => {
                      canvasSelection.current = selection;
                      const node = canvasOf(
                        bookRef.current.current.current!,
                        flowRef.current,
                      )?.nodes.find((n) => n.id === selection.nodeId);
                      setSelectedObject(
                        node?.content.type === "image" ? node.content : null,
                      );
                    }}
                    onAnnotation={requestAnnotation}
                    onLeafOpen={switchFlow}
                    onObjectDoubleClick={(hit) =>
                      objectDoubleClick.current(hit)
                    }
                    onInspect={showSnapshot}
                    onUndo={undo}
                    onRedo={redo}
                  />
                )}
              </div>
              <footer hidden={!full || isCanvas} className="document-footer">
                <span>
                  {flowId === "main"
                    ? `第 ${status.pageIndex || 1} 页 / 共 ${status.pages} 页`
                    : `活页 · ${status.pages} 张纸`}
                </span>
                <span>
                  {Array.from(elementText(activeFlow.main)).length} 字符
                </span>
                <span
                  className={`save-indicator ${book.saveState}`}
                  title={`修订 r${activeDoc.revision}`}
                >
                  <span className="status-dot" />
                  {saveLabel}
                </span>
                <div className="zoom-controls">
                  <IconButton
                    icon={Minus}
                    label="缩小"
                    disabled={zoom <= 0.3}
                    onClick={() => adjustDocumentZoom(-0.1)}
                  />
                  <button
                    type="button"
                    title="自动适合整页"
                    onClick={() => setFit("page")}
                  >
                    {`${Math.round(zoom * 100)}%`}
                  </button>
                  <IconButton
                    icon={Plus}
                    label="放大"
                    disabled={zoom >= 1.5}
                    onClick={() => adjustDocumentZoom(0.1)}
                  />
                </div>
              </footer>
            </div>
            <div className="notes-pane" hidden={!full || !inspector}>
              <NotesSidebar
                viewStateOwner={viewOwner}
                viewStateKey={`notes:${activeDoc.id}`}
                key={activeDoc.id}
                entries={activeDoc.notes || []}
                currentFlowTitle={activeLeaf?.title || activeDoc.title}
                flowTitle={(id) =>
                  id === "main"
                    ? "主文档"
                    : activeDoc.leaves.find((l) => l.id === id)?.title ||
                      "来源不可用"
                }
                anchorState={noteState}
                canEdit={canEdit}
                reason={readOnlyReason}
                selectionText={status.selectionText}
                composeRequest={composeRequest}
                onCreate={createNote}
                onBindSelection={bindAnnotation}
                onUpdate={(id, text) => updateNote(id, { text })}
                onResolve={(id, resolved) => updateNote(id, { resolved })}
                onDelete={deleteNote}
                onLocate={locateNote}
                onClose={() => {
                  setInspector(false);
                  setFit("page");
                }}
                leafCount={activeDoc.leaves.length}
                leafPanel={
                  <LeafBooksPanel
                    document={activeDoc}
                    flowId={flowId}
                    canEdit={canEdit}
                    onNew={() => beginLeaf()}
                    onReference={() => beginLeaf("reference")}
                    onOpen={switchFlow}
                    onLocate={locateLeaf}
                    onUnlink={unlinkLeaf}
                    onConvert={convertNote}
                    onResolve={(id, resolved) => {
                      if (canEdit)
                        book.mutate((d) => {
                          const leaf = d.leaves.find((l) => l.id === id);
                          if (leaf) {
                            leaf.resolved = resolved;
                            leaf.updatedAt = new Date().toISOString();
                          }
                        });
                    }}
                  />
                }
              />
            </div>
          </div>
        </section>
        {full && surface === "library" && (
          <LibrarySurface
            docs={book.docs}
            officeDocs={book.officeDocs}
            officeRecovery={<OfficeRecoveryList drafts={book.officeRecoveryDrafts} disabled={book.transitioning} onRecover={book.recoverDraft} />}
            {...(book.officeAvailable ? { onNewOffice: (kind: "workbook" | "deck") => void run(() => book.addOffice(kind, kind === "workbook" ? "新工作簿" : "新演示文稿")) } : {})}
            activeId={book.source ? "" : activeDoc.id}
            templates={book.templates}
            templateWarnings={book.templateWarnings}
            templatesLoading={book.templatesLoading}
            onRetryTemplates={() => void run(book.refreshTemplates)}
            onOpenDoc={changeDoc}
            onNew={openNew}
            onImportFile={onImportFile}
            onOpenSnapshot={nativeOpen}
            onOpenOriginalSource={() => void run(book.openOriginalSource)}
            openingOriginalSource={book.openingOriginalSource}
            onSettings={() => setDialog("settings")}
            onReviewFormats={() => {
              viewOwner.setViewState({
                ...viewOwner.getViewState<Record<string, unknown>>(),
                reviewSection: "formats",
              });
              setSurface("review");
            }}
            onDeleteTemplate={(id) => {
              setDeleteTemplateId(id);
              setDialog("delete-template");
            }}
            onSaveTemplate={beginTemplate}
            onReturn={() => {
              book.restoreCurrentBinding();
              setSurface("editor");
            }}
            currentDocument={activeDoc}
            currentSourceLabel={
              book.source?.kind === "original_file"
                ? "原文件 · .ycnote"
                : book.source?.kind === "artifact"
                  ? "提取文本工件"
                  : "原生库文档"
            }
            currentFlowTitle={activeLeaf?.title || "主文档"}
            saveLabel={saveLabel}
            onProperties={openProperties}
            onExport={() => setDialog("export")}
            onSave={() => void run(() => book.flush())}
            canSave={canSave}
          />
        )}
        {full && surface === "review" && (
          <NotebookDesignReview
            viewOwner={viewOwner}
            current={
              <ProductionReview
                document={activeDoc}
                sourceLabel={
                  book.source?.kind === "original_file"
                    ? "同一授权原文件"
                    : "本机原生文档库"
                }
                capabilities={book.sourceCapabilities}
                saveLabel={saveLabel}
              />
            }
          />
        )}
      </main>
      {full && dialog === "properties" && (
        <Modal title="文档属性" wide onClose={() => setDialog(null)}>
          {isCanvas ? (
            <div className="dialog-body">
              <label className="field-label">
                {activeLeaf ? "活页本名称" : "文档名称"}
                <input
                  aria-label={activeLeaf ? "活页本名称" : "文档名称"}
                  maxLength={200}
                  value={activeLeaf?.title || activeDoc.title}
                  readOnly={!canModifyDocument}
                  onChange={(e) => {
                    if (canModifyDocument)
                      book.mutate((d) => {
                        surfaceOf(d, flowId)!.title = e.target.value;
                      }, `rename:${flowId}`);
                  }}
                />
              </label>
              <dl className="property-list">
                <dt>文档类型</dt>
                <dd>独立无限画布</dd>
                <dt>官方模板</dt>
                <dd>official.infinite-canvas</dd>
                <dt>对象</dt>
                <dd>{activeCanvas?.nodes.length || 0}</dd>
                <dt>状态</dt>
                <dd>
                  {saveLabel} · r{activeDoc.revision}
                </dd>
              </dl>
              <CommandButton icon={Eye} onClick={showSnapshot}>
                查看真实内容
              </CommandButton>
            </div>
          ) : (
            propertyPanel
          )}
        </Modal>
      )}
      <input
        ref={imageInput}
        className="sr-only"
        type="file"
        accept="image/png,image/jpeg,image/webp"
        onChange={(e) => {
          const file = e.target.files?.[0];
          if (file) void run(() => uploadImage(file));
          e.target.value = "";
        }}
      />

      {toast && (
        <div className="toast" role="status">
          <AlertCircle size={17} />
          <span>{toast}</span>
          <IconButton icon={X} label="关闭提示" onClick={() => setToast("")} />
        </div>
      )}
      {full && dialog === "new" && (
        <Modal title="新建文档" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <div className="new-kind-options">
              <label>
                <input
                  type="radio"
                  name="document-kind"
                  checked={newKind === "paged"}
                  onChange={() => setNewKind("paged")}
                />
                <FileText size={18} />
                标准分页文档
              </label>
              <label>
                <input
                  type="radio"
                  name="document-kind"
                  checked={newKind === "canvas"}
                  onChange={() => setNewKind("canvas")}
                />
                <Shapes size={18} />
                无限画布 · 官方模板
              </label>
            </div>
            <label className="field-label">
              文档名称
              <input
                data-initial-focus
                aria-label="新文档名称"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder={newKind === "canvas" ? "无限画布" : "未命名文档"}
              />
            </label>
            {newKind === "paged" && (
              <label className="field-label">
                页面模板
                <select
                  value={selectedTemplate}
                  onChange={(e) => setSelectedTemplate(e.target.value)}
                >
                  <option value="">空白页 · 1 页</option>
                  {book.templates.map((t) => (
                    <option key={t.id} value={t.id}>
                      {t.name}
                      {t.unit
                        ? " · " + t.unit.pages.length + " 页/组"
                        : " · 旧内容模板"}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </div>
          <footer>
            <CommandButton icon={X} onClick={() => setDialog(null)}>
              取消
            </CommandButton>
            <CommandButton
              icon={Plus}
              onClick={createDocument}
              disabled={book.transitioning}
              primary
            >
              创建文档
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "leaf" && (
        <Modal
          title={leafMode === "new" ? "新建活页本" : "引用已有活页本"}
          onClose={() => setDialog(null)}
        >
          <div className="dialog-body">
            {!leafDraft.current?.unbound && (
              <div className="segmented full">
                <button
                  type="button"
                  className={leafMode === "new" ? "active" : ""}
                  onClick={() => setLeafMode("new")}
                >
                  新建活页本
                </button>
                <button
                  type="button"
                  className={leafMode === "reference" ? "active" : ""}
                  disabled={!activeDoc.leaves.length}
                  onClick={() => setLeafMode("reference")}
                >
                  引用已有
                </button>
              </div>
            )}
            {leafMode === "new" ? (
              <>
                <label className="field-label">
                  活页本名称
                  <input
                    data-initial-focus
                    aria-label="新活页本名称"
                    maxLength={200}
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    placeholder="补充记录"
                  />
                </label>
                <div className="new-kind-options">
                  <label>
                    <input
                      type="radio"
                      name="leaf-kind"
                      checked={leafKind === "paged"}
                      onChange={() => setLeafKind("paged")}
                    />
                    <FileText size={18} />
                    标准页
                  </label>
                  <label>
                    <input
                      type="radio"
                      name="leaf-kind"
                      checked={leafKind === "canvas"}
                      onChange={() => setLeafKind("canvas")}
                    />
                    <Shapes size={18} />
                    无限画布
                  </label>
                </div>
                {leafKind === "paged" && (
                  <label className="field-label">
                    活页本模板
                    <select
                      aria-label="活页本模板"
                      value={selectedTemplate}
                      onChange={(e) => setSelectedTemplate(e.target.value)}
                    >
                      <option value="">标准空白页 · A4</option>
                      {book.templates.map((t) => (
                        <option key={t.id} value={t.id}>
                          {t.name} · {t.page.paper}
                          {t.unit ? " · " + t.unit.pages.length + " 页/组" : ""}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </>
            ) : (
              <label className="field-label">
                引用目标
                <select
                  aria-label="已有活页本"
                  value={referenceBookId}
                  onChange={(e) => setReferenceBookId(e.target.value)}
                >
                  {activeDoc.leaves.map((l) => (
                    <option key={l.id} value={l.id}>
                      {l.title} · {l.kind === "canvas" ? "画布" : "标准页"}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <dl className="property-list">
              <dt>引用来源</dt>
              <dd>
                {leafDraft.current?.unbound
                  ? "未设置引用"
                  : activeLeaf?.title || "主文档"}
              </dd>
              <dt>绑定位置</dt>
              <dd className="leaf-anchor-preview">
                {leafDraft.current?.unbound
                  ? "无"
                  : leafDraft.current?.text?.quote ||
                    leafDraft.current?.canvas?.quote ||
                    (leafDraft.current?.objectId ||
                    leafDraft.current?.canvas?.nodeId
                      ? "所选对象"
                      : "当前光标 / 画布位置")}
              </dd>
            </dl>
          </div>
          <footer>
            <CommandButton icon={X} onClick={() => setDialog(null)}>
              取消
            </CommandButton>
            <CommandButton
              icon={leafMode === "new" ? Plus : Link2}
              onClick={createLeaf}
              disabled={
                !canEdit || (leafMode === "reference" && !referenceBookId)
              }
              primary
            >
              {leafMode === "new" ? "建立活页本" : "添加引用"}
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "delete-leaf" && (
        <Modal title="删除活页本" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <p>
              删除“{activeDoc.leaves.find((l) => l.id === deleteLeafId)?.title}
              ”的全部内容及其内部日志、评论，并清理指向它的引用标记。
            </p>
            <p>它引用的其他活页本会保留。普通原文不会删除，此操作可以撤销。</p>
          </div>
          <footer>
            <CommandButton icon={X} onClick={() => setDialog(null)}>
              取消
            </CommandButton>
            <CommandButton
              icon={Trash2}
              onClick={removeLeaf}
              disabled={!canEdit}
            >
              删除此活页本
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "semantic" && semanticDraft && (
        <Modal
          title={semanticInsert === "replace" ? "编辑语义块" : "构建语义块"}
          wide
          onClose={() => {
            if (!busy) setDialog(null);
          }}
        >
          <SemanticBuilder
            interactionState={interactionState}
            {...(widgetDrafts.semantic
              ? { initialDraft: widgetDrafts.semantic }
              : {})}
            onDraftChange={(draft) => {
              widgetDrafts.semantic = draft;
            }}
            initial={semanticDraft}
            width={semanticWidth}
            block={semanticBlock}
            maxWidth={isCanvas ? 1600 : contentWidth}
            onSave={saveSemantic}
            onCancel={() => {
              if (!busy) setDialog(null);
            }}
          />
          {busy && (
            <p className="dialog-note" role="status">
              正在生成图形回退并写入…
            </p>
          )}
        </Modal>
      )}
      {(dialog === "symbol" || dialog === "symbol-edit") && (
        <Modal title="插入符号" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <div className="symbol-grid">
              {[
                "→",
                "↔",
                "⇒",
                "⇐",
                "↑",
                "↓",
                "{",
                "}",
                "[",
                "]",
                "∞",
                "∴",
                "∵",
                "≠",
                "≈",
                "✓",
                "○",
                "□",
                "△",
                "±",
                "×",
                "÷",
                "∈",
                "∑",
              ].map((s) => (
                <button
                  type="button"
                  className={s === symbol ? "active" : ""}
                  key={s}
                  onClick={() => setSymbol(s)}
                >
                  {s}
                </button>
              ))}
            </div>
            <label className="field-label">
              符号
              <input
                value={symbol}
                onChange={(e) => setSymbol(e.target.value)}
              />
            </label>
            <label className="check-field">
              <input
                type="checkbox"
                checked={graphicSymbol}
                onChange={(e) => setGraphicSymbol(e.target.checked)}
              />
              作为可缩放图形
            </label>
            {graphicSymbol && (
              <label className="field-label">
                私人定义 <small>可留空</small>
                <textarea
                  rows={3}
                  value={symbolDefinition}
                  onChange={(e) => setSymbolDefinition(e.target.value)}
                />
              </label>
            )}
          </div>
          <footer>
            <CommandButton
              icon={Check}
              primary
              onClick={() => {
                const el = graphicSymbol
                  ? makeSymbol(
                      symbol,
                      symbolDefinition,
                      dialog === "symbol-edit" ? selectedObject?.id : undefined,
                    )
                  : { value: symbol };
                if (dialog === "symbol-edit" && selectedObject)
                  replaceObjects([selectedObject.id!], [el]);
                else editor.current?.insert([el]);
                setDialog(null);
              }}
            >
              确定
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "table" && (
        <TableDialog
          inTable={!!status.inTable}
          onClose={() => setDialog(null)}
          onInsert={(rows, cols) => {
            format("table", { rows, cols });
            setDialog(null);
          }}
          onCommand={format}
        />
      )}
      {full && dialog === "page" && (
        <Modal title="页面设置" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <label className="field-label">
              方向
              <select
                value={activePage.landscape ? "landscape" : "portrait"}
                onChange={(e) =>
                  editPage({ landscape: e.target.value === "landscape" })
                }
              >
                <option value="portrait">纵向</option>
                <option value="landscape">横向</option>
              </select>
            </label>
            <div className="margin-grid">
              {["上", "右", "下", "左"].map((label, i) => (
                <label key={label} className="field-label">
                  {label}边距（mm）
                  <input
                    type="number"
                    min="10"
                    max="50"
                    value={activePage.margins[i]}
                    onChange={(e) => {
                      const margins = [
                        ...activePage.margins,
                      ] as PageSpec["margins"];
                      margins[i] = Math.min(
                        50,
                        Math.max(10, Number(e.target.value) || 10),
                      );
                      editPage({ margins });
                    }}
                  />
                </label>
              ))}
            </div>
            <p className="dialog-note">
              只改变当前{activeLeaf ? "活页" : "主文档"}
              的纸张。正文按新尺寸重新排版。
            </p>
          </div>
          <footer>
            <CommandButton icon={Check} onClick={() => setDialog(null)} primary>
              完成
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "export" && (
        <Modal title="导出文档副本" onClose={() => setDialog(null)}>
          <NativeExportPanel
            document={activeDoc}
            flowId={flowId}
            onSaveBytes={book.exportBytes}
            trackOperation={trackEdit}
            onClose={() => setDialog(null)}
            pdfUnavailableReason={isCanvas ? "画布内容尚不支持分页 PDF，请另存原生文档。" : undefined}
            readPdfPages={async (document, exportFlowId) => {
              const source = editor.current;
              const stillCurrent = () => source !== null && editor.current === source &&
                bookRef.current.current.current === document && flowRef.current === exportFlowId;
              if (!stillCurrent() || !source || surfaceOf(document, exportFlowId)?.kind === "canvas") {
                throw new Error("当前正文已经切换，请重新打开导出面板。");
              }
              const pages = await source.capturePdfPages();
              if (!stillCurrent()) throw new Error("导出期间正文已改变，请重新生成副本。");
              return pages;
            }}
          />
        </Modal>
      )}
      {full && dialog === "delete-template" && (
        <Modal title="移除内容模板" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <p>
              移除「
              {book.templates.find((t) => t.id === deleteTemplateId)?.name ||
                "此模板"}
              」？已经创建的文档不会改变。
            </p>
          </div>
          <footer>
            <CommandButton icon={X} onClick={() => setDialog(null)}>
              保留
            </CommandButton>
            <CommandButton
              icon={Trash2}
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  setBusy(true);
                  try {
                    await book.deleteTemplate(deleteTemplateId);
                    setDialog(null);
                    notify("模板已移除，旧文档保持不变。");
                  } finally {
                    setBusy(false);
                  }
                })
              }
            >
              移除模板
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "save-template" && (
        <Modal title="设置重复模板页组" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <label className="field-label">
              模板名称
              <input
                data-initial-focus
                maxLength={100}
                value={currentTemplateName}
                onChange={(e) => setCurrentTemplateName(e.target.value)}
              />
            </label>
            <label className="template-count">
              每组页数
              <input
                aria-label="每组页数"
                type="number"
                min="1"
                max="16"
                value={templatePages}
                onChange={(e) =>
                  setTemplatePages(
                    Math.max(1, Math.min(16, Number(e.target.value) || 1)),
                  )
                }
              />
              <span>页</span>
            </label>
            <dl className="property-list">
              <dt>取样来源</dt>
              <dd>
                当前文档的前 {Math.min(templatePages, templateCapture.length)}{" "}
                张实际页面
              </dd>
              <dt>补齐</dt>
              <dd>
                {Math.max(0, templatePages - templateCapture.length)} 张空白页
              </dd>
              <dt>新增行为</dt>
              <dd>另起新页，追加完整的 {templatePages} 页模板</dd>
            </dl>
            <p className="dialog-note">
              保存后同时设为当前文档的新增页模板。已有内容不变；正文写满只生成空白续页。跨页表格暂不能固化为页模板。
            </p>
            {hasTemplateLeafRefs && (
              <p role="alert" className="dialog-note">
                模板不能携带没有目标文档的活页引用。
              </p>
            )}
          </div>
          <footer>
            <CommandButton
              icon={Save}
              primary
              disabled={
                hasTemplateLeafRefs || busy || !currentTemplateName.trim()
              }
              onClick={savePageTemplate}
            >
              保存并应用
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "settings" && (
        <Modal title="笔记本设置" onClose={() => setDialog(null)}>
          <div className="dialog-body">
            <div className="toggle-line">
              <span>
                <strong>语义块高级编辑</strong>
                <small>关闭后保留旧块、输出和原始载荷</small>
              </span>
              <input
                type="checkbox"
                role="switch"
                aria-label="语义块高级编辑"
                aria-checked={moduleEnabled}
                checked={moduleEnabled}
                onChange={(e) => setModuleEnabled(e.target.checked)}
              />
            </div>
            <div className="settings-section">
              <h3>完整数据检查</h3>
              <CommandButton icon={Eye} onClick={showSnapshot}>
                查看当前完整内容
              </CommandButton>
            </div>
          </div>
        </Modal>
      )}
      {full && dialog === "snapshot" && (
        <Modal title="真实内容 · 只读检查" wide onClose={() => setDialog(null)}>
          <div
            className="snapshot-tabs"
            role="tablist"
            aria-label="内容检查视图"
          >
            {(
              [
                ["raw", "完整 JSON"],
                ["projection", "代换结果 JSON"],
                ["text", "自然语言"],
              ] as const
            ).map(([key, label]) => (
              <button
                type="button"
                role="tab"
                aria-selected={snapshotTab === key}
                className={snapshotTab === key ? "active" : ""}
                key={key}
                onClick={() => setSnapshotTab(key)}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="snapshot-metadata">
            <span>已保存修订 r{snapshotRevision}</span>
            <span>原始内容与派生结果分开，不改写原文</span>
          </div>
          <div className="dialog-body">
            {snapshotTab === "text" ? (
              <pre className="projection-output">
                {projectedText || "（正文输出为空）"}
              </pre>
            ) : (
              <pre className="snapshot">
                {(snapshotTab === "raw" ? snapshotText : projectionJson)
                  .length > 200000
                  ? (snapshotTab === "raw"
                      ? snapshotText
                      : projectionJson
                    ).slice(0, 200000) + "\n…界面截断，下载包含完整内容。"
                  : snapshotTab === "raw"
                    ? snapshotText
                    : projectionJson}
              </pre>
            )}
          </div>
          <footer>
            <CommandButton
              icon={Download}
              onClick={() =>
                download(
                  new Blob(
                    [
                      snapshotTab === "raw"
                        ? snapshotText
                        : snapshotTab === "projection"
                          ? projectionJson
                          : projectedText,
                    ],
                    {
                      type:
                        snapshotTab === "text"
                          ? "text/plain"
                          : "application/json",
                    },
                  ),
                  `${safeName(activeDoc.title)}-${snapshotTab}.${snapshotTab === "text" ? "txt" : "json"}`,
                )
              }
            >
              下载当前完整内容
            </CommandButton>
          </footer>
        </Modal>
      )}
      {full && dialog === "ink" && (
        <Modal
          title={inkDraft ? "编辑手写图" : "新建手写图"}
          wide
          onClose={() => {
            if (!busy) setDialog(null);
          }}
        >
          <fieldset className="ink-dialog-body" disabled={busy}>
            <InkEditor
              interactionState={interactionState}
              {...(widgetDrafts.ink ? { initialDraft: widgetDrafts.ink } : {})}
              onDraftChange={(draft) => {
                widgetDrafts.ink = draft;
              }}
              {...(inkDraft ? { initial: inkDraft } : {})}
              maxWidth={isCanvas ? 1000 : contentWidth}
              onSave={saveInk}
              onCancel={() => {
                if (!busy) setDialog(null);
              }}
            />
          </fieldset>
          {busy && (
            <p className="dialog-note" role="status">
              正在保存笔迹与图形回退…
            </p>
          )}
        </Modal>
      )}
      {full && fieldSession && canEdit && !dialog && (
        <ObjectFieldEditor
          interactionState={interactionState}
          key={`${fieldSession.objectId}:${fieldSession.field.id}`}
          session={fieldSession}
          {...(widgetDrafts.field ? { initialDraft: widgetDrafts.field } : {})}
          onDraftChange={(draft) => {
            widgetDrafts.field = draft;
          }}
          onSave={(text) => trackEdit(() => saveObjectField(text))}
          onCancel={() => setFieldSession(null)}
        />
      )}
    </div>
  );
}

function TableDialog({
  onClose,
  onInsert,
  onCommand,
  inTable,
}: {
  onClose: () => void;
  onInsert: (r: number, c: number) => void;
  onCommand: (action: string, value?: unknown) => void;
  inTable: boolean;
}) {
  const [rows, setRows] = useState(3),
    [cols, setCols] = useState(2);
  return (
    <Modal title="表格" onClose={onClose}>
      <div className="dialog-body">
        <div className="margin-grid">
          <label className="field-label">
            行
            <input
              type="number"
              min="1"
              max="30"
              value={rows}
              onChange={(e) =>
                setRows(Math.max(1, Math.min(30, Number(e.target.value) || 1)))
              }
            />
          </label>
          <label className="field-label">
            列
            <input
              type="number"
              min="1"
              max="8"
              value={cols}
              onChange={(e) =>
                setCols(Math.max(1, Math.min(8, Number(e.target.value) || 1)))
              }
            />
          </label>
        </div>
        <div
          className="table-grid-preview"
          style={{ gridTemplateColumns: `repeat(${cols},1fr)` }}
        >
          {Array.from(
            { length: rows * cols },
            (_, i) => `cell-${Math.floor(i / cols)}-${i % cols}`,
          ).map((id) => (
            <i key={id} />
          ))}
        </div>
        <h3>当前表格</h3>
        <fieldset
          className="table-commands"
          disabled={!inTable}
          title={inTable ? "当前表格操作" : "未定位到表格"}
        >
          <CommandButton
            icon={Plus}
            onClick={() => {
              onCommand("tableRowAdd");
              onClose();
            }}
          >
            在下方加行
          </CommandButton>
          <CommandButton
            icon={Plus}
            onClick={() => {
              onCommand("tableColAdd");
              onClose();
            }}
          >
            在右侧加列
          </CommandButton>
          <CommandButton
            icon={Square}
            onClick={() => {
              onCommand("tableMerge");
              onClose();
            }}
          >
            合并单元格
          </CommandButton>
          <CommandButton
            icon={Trash2}
            onClick={() => {
              onCommand("tableDelete");
              onClose();
            }}
          >
            删除表格
          </CommandButton>
        </fieldset>
      </div>
      <footer>
        <CommandButton
          icon={Table2}
          onClick={() => onInsert(rows, cols)}
          primary
        >
          插入表格
        </CommandButton>
      </footer>
    </Modal>
  );
}

function ReviewSurface() {
  const [filter, setFilter] = useState("全部"),
    [query, setQuery] = useState("");
  const selected = requirements.filter(
    (x) =>
      (filter === "全部" || x.state === filter) &&
      (!query || `${x.id}${x.title}${x.intent}${x.behavior}`.includes(query)),
  );
  return (
    <div className="review-surface">
      <header className="review-heading">
        <h1>重新理解这份笔记本</h1>
        <p>
          先让文档成立，再让局部表达变得更丰富。下面逐条区分你的要求、本版行为与仍待解决的问题。
        </p>
        <div className="review-meta">
          <span>2026-10-22</span>
          <span>独立重构稿</span>
          <span>不覆盖旧版</span>
        </div>
      </header>
      <section className="review-section">
        <h2>先纠正上一版的六个判断</h2>
        <div className="correction-list">
          {corrections.map(([title, text]) => (
            <div key={title}>
              <h3>{title}</h3>
              <p>{text}</p>
            </div>
          ))}
        </div>
      </section>
      <section className="review-section">
        <h2>一套内容，几种不同职责</h2>
        <div className="model-diagram">
          <div className="model-root">
            <BookOpen size={20} />
            <strong>笔记本容器</strong>
            <span>文档目录与持久化</span>
          </div>
          <div className="model-branches">
            <div>
              <h3>主文档</h3>
              <p>连续正文 → 标准页 1、2、3…</p>
              <small>页是排版结果，不是独立文字盒子。</small>
            </div>
            <div>
              <h3>侧挂活页</h3>
              <p>稳定引用 → 独立连续正文 → 多张标准纸</p>
              <small>不参与主页码；可以继续关联活页。</small>
            </div>
          </div>
          <div className="model-bottom">
            <span>模板：复制页面规则与起始内容</span>
            <span>语义块：局部视觉 + 用户输出 + 原始子元素</span>
            <span>媒体：通用对象外壳 + 资源 + 回退</span>
          </div>
        </div>
      </section>
      <section className="review-section">
        <div className="section-heading">
          <h2>逐条对照</h2>
          <span>
            {selected.length} / {requirements.length}
          </span>
        </div>
        <div className="review-filters">
          <div className="filter-tabs">
            {["全部", "可操作", "部分实现", "暂不实现", "待裁决"].map((f) => (
              <button
                type="button"
                className={filter === f ? "active" : ""}
                key={f}
                onClick={() => setFilter(f)}
              >
                {f}
              </button>
            ))}
          </div>
          <label className="review-search">
            <Search size={15} />
            <input
              aria-label="检索设计要求"
              placeholder="检索要求"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
        </div>
        <div className="requirements">
          {selected.map((item) => (
            <details className="requirement" key={item.id}>
              <summary>
                <span className="req-id">{item.id}</span>
                <span className="req-title">
                  {item.title}
                  <small>{item.group}</small>
                </span>
                <span className={`capability-state state-${item.state}`}>
                  {item.state}
                </span>
                <ChevronDown size={16} />
              </summary>
              <div className="req-body">
                <dl>
                  <dt>你的意图</dt>
                  <dd>{item.intent}</dd>
                  <dt>本版对应</dt>
                  <dd>{item.behavior}</dd>
                  <dt>依据</dt>
                  <dd>{item.evidence}</dd>
                  {item.limit && (
                    <>
                      <dt>边界</dt>
                      <dd className="limit">{item.limit}</dd>
                    </>
                  )}
                </dl>
              </div>
            </details>
          ))}
        </div>
      </section>
      <section className="review-section">
        <h2>最小核心，重新划界</h2>
        <p>
          最小核心不是把全部需求塞进一个包，而是一个能独立完成“打开 → 写入 →
          选择修改 → 撤销 → 保存 → 重开”的编辑会话。
        </p>
        <div className="architecture-list">
          <div>
            <strong>文档会话</strong>
            <p>
              内容所有权、修订、命令协调、保存失败与恢复。没有它，正文只是临时画面。
            </p>
          </div>
          <div>
            <strong>可替换编辑器适配</strong>
            <p>
              成熟引擎负责文字、输入法、选择、行和页；外部只依赖读取、编辑、对象和页面接口。测试快照保留完整载荷，不把它提前宣称为最终原生格式。
            </p>
          </div>
          <div>
            <strong>对象与资源外壳</strong>
            <p>
              位置、尺寸、回退文字/视觉与原始载荷。模块不知道别人如何编辑，但必须能忠实保存和移动已有内容。
            </p>
          </div>
          <div>
            <strong>上层组合</strong>
            <p>
              目录管理文档；活页管理独立内容的关联；模板复制规则；语义块管理图形与输出；LLM
              只消费读取接口。这些都不反向成为普通文字的前提。
            </p>
          </div>
        </div>
      </section>
      <section className="review-section">
        <h2>日志和单词本，各自提供什么</h2>
        <div className="comparison-table">
          <table>
            <thead>
              <tr>
                <th>现有组件</th>
                <th>保留的经验</th>
                <th>不继承的约束</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>日志</td>
                <td>成熟富文本、明确的选择与保存边界、普通记录工作流</td>
                <td>
                  仅运行期的正文事实、组件窗口生命周期、编辑库私有 JSON
                  作为长期格式
                </td>
              </tr>
              <tr>
                <td>单词本</td>
                <td>固定格式对学习行为的约束、逐格聚焦、稳定字段身份</td>
                <td>
                  独立表单数据系统、用最新模板覆盖旧条目、静默删除历史字段
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p>
          新版以你重新提出的文档设计为主。旧组件是使用经验，不是新模型必须兼容的形状；本次不迁移、不改写它们。
        </p>
      </section>
      <section className="review-section">
        <h2>还不能替你决定的事</h2>
        <div className="questions-list">
          {openQuestions.map((q) => (
            <div key={q.title}>
              <h3>{q.title}</h3>
              <p>{q.text}</p>
            </div>
          ))}
        </div>
      </section>
      <section className="review-section sources-section">
        <h2>本次依据与技术选择</h2>
        <p>
          重新阅读了交接包中的六轮用户原文、0.3
          全文、实现交接与审批记录，并以本线程后续裁决覆盖旧内容。0.6 手册和旧
          Lab 只作为被审查对象，不作为新的用户授权。
        </p>
        <ul>
          <li>
            CONVERSATION_TRANSCRIPT.md：用户原文
            7–48、1134–1150、2211–2217、3831–3833、3960–3964、4120–4126。
          </li>
          <li>
            YICHEN_SEMANTIC_NOTEBOOK_DESIGN_BASELINE_V0.3.md：文档、选择、对象、拓印、模板和模块边界。
          </li>
          <li>
            本线程后续裁决：多文档、主页/活页、行规则、机械合并、LLM
            与导入后置。
          </li>
          <li>
            2026-10
            项目原则：笔记本是本机持久模块；窗口只是投影。本测试没有新增联网共享。
          </li>
        </ul>
        <p>
          正文采用{" "}
          <a
            href="https://github.com/Hufe921/canvas-editor"
            target="_blank"
            rel="noreferrer"
          >
            Canvas Editor
          </a>{" "}
          的分页和交互能力，隔离在适配层；DOCX 使用项目已有的{" "}
          <a href="https://docx.js.org/" target="_blank" rel="noreferrer">
            docx
          </a>{" "}
          库。库的功能声明不等于本产品已通过所有边界测试，特别是中文输入法、跨页长表格和字体一致性。
        </p>
      </section>
      <footer className="review-end">
        先审查真实操作，再逐项收紧合同。未通过的能力不写成已完成。
      </footer>
    </div>
  );
}

