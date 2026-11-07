/// <reference path="./canvas-editor.d.ts" />
import Editor, {
  EDITOR_CLIPBOARD,
  EditorMode,
  EditorZone,
  ElementType,
  ListStyle,
  ListType,
  LocationPosition,
  PageMode,
  RowFlex,
  SurroundPosition,
  TitleLevel,
  type IEditorData,
  type IElement,
  type IRangeStyle,
} from "@hufe921/canvas-editor/dist/canvas-editor.js";
import {
  clone,
  paperSizes,
  uid,
  type EditorStatus,
  type ElementData,
  type FlowData,
  type PageSpec,
} from "../document-core/contracts.js";
import {
  newDocument,
  snapshotLimits,
} from "../document-core/document-model.js";
import {
  anchorState,
  independentAnchorRuns,
  withoutAnnotationAnchors,
} from "../document-core/annotation-anchors.js";
import { leafIdFromUrl } from "../document-core/objects.js";
import {
  assertDocumentEditorPresentation,
  type DocumentEditorPresentation,
} from "./presentation.js";
import "./document-editor.css";
import { documentPdfPagesFromImages } from "./page-image-export.js";
import {
  PDF_EXPORT_MAX_PAGES,
  type DocumentPdfPageInput,
} from "../document-io/pdf-page-contract.js";

export type EditorChangeSource = "typing" | "command";

declare const annotationSelectionBrand: unique symbol;
export interface AnnotationSelection {
  readonly quote: string;
  readonly [annotationSelectionBrand]: true;
}

declare const insertionPointBrand: unique symbol;
export interface InsertionPoint {
  readonly [insertionPointBrand]: true;
}

export interface DocumentObjectDoubleClick {
  element: ElementData;
  pageNo: number;
  point: { x: number; y: number };
  normalizedPoint: { x: number; y: number };
  clientPoint: { x: number; y: number };
  bounds: { left: number; top: number; width: number; height: number };
}

type EngineRange = ReturnType<Editor["command"]["getRange"]>;
interface CapturedAnnotationSelection {
  fingerprint: string;
  range: EngineRange;
  generation: number;
}

function annotationTextSelection(elements: ElementData[]): boolean {
  return (
    elements.length > 0 &&
    elements.every((element) => {
      if (element.hide || element.control || Array.isArray(element.trList))
        return false;
      if (
        Array.isArray(element.valueList) &&
        ["title", "list", "area", "hyperlink", "date"].includes(
          element.type || "",
        )
      ) {
        return annotationTextSelection(element.valueList as ElementData[]);
      }
      return (
        !element.type ||
        ["text", "superscript", "subscript"].includes(element.type)
      );
    })
  );
}

export interface DocumentEditorConfig {
  content: FlowData;
  page: PageSpec;
  looseLeaf: boolean;
  presentation?: DocumentEditorPresentation;
  readOnly?: boolean;
  onChange: (content: FlowData, source?: EditorChangeSource) => void;
  onStatus: (status: EditorStatus) => void;
  onLeafOpen?: (id: string) => void;
  onObjectDoubleClick?: (hit: DocumentObjectDoubleClick) => void;
  onWarning?: (message: string) => void;
}

const pxPerMm = 96 / 25.4;
const titleLevels = [
  TitleLevel.FIRST,
  TitleLevel.SECOND,
  TitleLevel.THIRD,
  TitleLevel.FOURTH,
  TitleLevel.FIFTH,
  TitleLevel.SIXTH,
];

function pageDimensions(page: PageSpec): [number, number] {
  const [width, height] = paperSizes[page.paper];
  return page.landscape
    ? [height * pxPerMm, width * pxPerMm]
    : [width * pxPerMm, height * pxPerMm];
}

function visit(
  elements: ElementData[],
  visitor: (element: ElementData) => void,
): void {
  for (const element of elements) {
    visitor(element);
    if (Array.isArray(element.valueList))
      visit(element.valueList as ElementData[], visitor);
    if (Array.isArray(element.trList)) {
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[]) {
        for (const cell of row.tdList) visit(cell.value, visitor);
      }
    }
    const control = element.control as { value?: ElementData[] } | undefined;
    if (Array.isArray(control?.value)) visit(control.value, visitor);
  }
}

// The engine expands hyperlink wrappers into glyphs. Carry metadata through that
// boundary, then restore it when the engine serializes the wrapper again.
function knownObjectExtension(
  element: ElementData,
): Record<string, unknown> | null {
  const extension = element.extension;
  if (!extension || typeof extension !== "object" || Array.isArray(extension))
    return null;
  const value = extension as Record<string, unknown>;
  return value.version === 1 &&
    [
      "yichen.semantic",
      "yichen.symbol",
      "yichen.ink",
      "yichen.ink-preview",
    ].includes(String(value.kind))
    ? value
    : null;
}

function prepare(
  elements: ElementData[],
  usedIds = new Set<string>(),
  renewImages = false,
): ElementData[] {
  // A naked empty record becomes a phantom glyph in 1.0.5, then disappears
  // during serialization. The engine supplies its own empty-document sentinel.
  const keep = (element: ElementData) =>
    element.value !== "" ||
    (element.type !== undefined && element.type !== "text") ||
    Object.keys(element).some((key) => key !== "value" && key !== "type");
  const result = clone(elements).filter(keep);
  visit(result, (element) => {
    if (Array.isArray(element.valueList))
      element.valueList = (element.valueList as ElementData[]).filter(keep);
    const control = element.control as { value?: ElementData[] } | undefined;
    if (Array.isArray(control?.value))
      control.value = control.value.filter(keep);
    if (Array.isArray(element.trList)) {
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[]) {
        for (const cell of row.tdList) cell.value = cell.value.filter(keep);
      }
    }
  });
  visit(result, (element) => {
    if (element.type !== "image" && element.id) usedIds.add(element.id);
  });
  visit(result, (element) => {
    if (element.type === "image") {
      const extension = knownObjectExtension(element);
      let id = renewImages
        ? undefined
        : element.id ||
          (typeof extension?.objectId === "string"
            ? extension.objectId
            : undefined);
      if (!id || usedIds.has(id)) {
        do {
          id = uid("image");
        } while (usedIds.has(id));
      }
      element.id = id;
      usedIds.add(id);
      if (extension) element.extension = { ...extension, objectId: id };
    }
    if (element.type !== "hyperlink" || !Array.isArray(element.valueList))
      return;
    for (const child of element.valueList as ElementData[]) {
      if (element.id && !child.id) child.id = element.id;
      if (element.extension !== undefined && child.extension === undefined)
        child.extension = clone(element.extension);
    }
  });
  return result;
}

function restore(elements: ElementData[]): ElementData[] {
  visit(elements, (element) => {
    if (element.type !== "hyperlink" || !Array.isArray(element.valueList))
      return;
    const child = (element.valueList as ElementData[]).find(
      (item) => item.extension !== undefined || item.id,
    );
    if (!child) return;
    if (child.id) element.id = child.id;
    if (child.extension !== undefined)
      element.extension = clone(child.extension);
  });
  return elements;
}

export class DocumentEditor {
  private static readonly scaleFocusRestoring = new WeakSet<Document>();
  private readonly engine: Editor;
  private readonly config: DocumentEditorConfig;
  private readonly extraAttrs = new Set<string>(["id", "extension"]);
  private disposed = false;
  private readonlyMode = false;
  private readingMode = false;
  private presentation: DocumentEditorPresentation = "full";
  private contentFingerprint = "";
  private contentGeneration = 0;
  private rangeStyle: IRangeStyle | null = null;
  private pageIndex = 1;
  private pendingStatus = false;
  private scaleFocusGuard: { stop: () => void; allow: () => void } | null = null;
  private pendingLeaf: string | null = null;
  private composing = false;
  private compositionEpoch = 0;
  private readonly compositionWaiters = new Set<() => void>();
  private page: PageSpec;
  private annotationIds = new Set<string>();
  private readonly annotationSelections = new WeakMap<
    AnnotationSelection,
    CapturedAnnotationSelection
  >();
  private readonly insertionPoints = new WeakMap<
    InsertionPoint,
    CapturedAnnotationSelection
  >();
  private positionContext: {
    isTable: boolean;
    tableId?: string;
    trIndex?: number;
    tdIndex?: number;
    tablePath?: unknown[];
  } = { isTable: false };

  constructor(
    private readonly container: HTMLDivElement,
    config: DocumentEditorConfig,
  ) {
    this.config = config;
    this.presentation = config.presentation ?? "full";
    assertDocumentEditorPresentation(this.presentation);
    this.readingMode = this.presentation === "read";
    this.readonlyMode = config.readOnly ?? false;
    this.page = clone(config.page);
    this.rememberAttrs(config.content);
    const [width, height] = pageDimensions(config.page);
    this.engine = new Editor(container, this.engineFlow(config.content), {
      defaultFont: "Microsoft YaHei",
      defaultSize: 16,
      defaultRowMargin: 1.35,
      width,
      height,
      margins: config.page.margins.map((mm) => mm * pxPerMm) as [
        number,
        number,
        number,
        number,
      ],
      pageMode: PageMode.PAGING,
      pageGap: 24,
      scale: 1,
      pageNumber: { disabled: config.looseLeaf, color: "#829087", size: 11 },
      pageBorder: { disabled: true },
      ruler: { disabled: true },
      header: { top: 28 },
      footer: { bottom: 28 },
      modeRule: { readonly: { imagePreviewerDisabled: true } },
      accessibility: { disabled: false },
      mode:
        this.readingMode || this.readonlyMode
          ? EditorMode.READONLY
          : EditorMode.EDIT,
    });
    this.engine.command.setInterceptor((command) => {
      const navigation = new Set([
        "executeMode",
        "executeCopy",
        "executeSelectAll",
        "executeSetRange",
        "executeReplaceRange",
        "executeSetPositionContext",
        "executeSetZone",
        "executeForceUpdate",
        "executeBlur",
        "executeHideCursor",
        "executeFocus",
        "executePageScale",
        "executeSearch",
        "executeSearchNavigateNext",
        "executeSearchNavigatePre",
        "executeLocationGroup",
        "executeLocationCatalog",
        "executeLocationControl",
      ]);
      if (navigation.has(command)) return;
      this.assertWritable();
      if (
        this.presentation === "quick" &&
        ![
          "executeBackspace",
          "executeCut",
          "executePaste",
          "executeUndo",
          "executeRedo",
          "executeInsertElementList",
          "executeSetValue",
          "executeReplace",
        ].includes(command)
      )
        this.assertWritable(true);
    });
    const input = container.querySelector<HTMLTextAreaElement>(".ce-inputarea");
    input?.setAttribute("aria-label", "正文编辑区");
    if (input) input.spellcheck = false;
    this.engine.override.paste = (event) => this.paste(event);
    this.engine.override.pasteImage = (blob) => {
      void this.pasteImages([blob]);
      return { preventDefault: true };
    };
    this.contentFingerprint = JSON.stringify(this.read());
    this.engine.listener.contentChange = () => {
      if (this.disposed) return;
      this.commitChange("typing");
      this.scheduleStatus();
    };
    this.engine.eventBus.on("input", (event) => {
      if (!(event instanceof InputEvent) || !event.isComposing)
        this.commitChange("typing");
    });
    this.engine.listener.rangeStyleChange = (style) => {
      this.rangeStyle = style;
      this.scheduleStatus();
    };
    this.engine.listener.pageSizeChange = () => this.scheduleStatus();
    this.engine.listener.intersectionPageNoChange = (pageNo) => {
      this.pageIndex = pageNo + 1;
      this.scheduleStatus();
    };
    this.engine.eventBus.on("rangeChange", this.scheduleStatus);
    this.engine.eventBus.on("positionContextChange", (payload) => {
      this.positionContext = clone(payload.value);
      this.scheduleStatus();
    });
    this.engine.eventBus.on("imageMousedown", this.scheduleStatus);
    container.addEventListener("mousedown", this.captureLeafMouseDown, true);
    container.addEventListener("keydown", this.captureDocumentNavigation, true);
    container.addEventListener("click", this.captureLeafClick, true);
    container.addEventListener("dblclick", this.captureObjectDoubleClick, true);
    container.addEventListener(
      "compositionstart",
      this.captureCompositionStart,
      true,
    );
    container.addEventListener(
      "compositionend",
      this.captureCompositionEnd,
      true,
    );
    for (const event of [
      "beforeinput",
      "cut",
      "paste",
      "drop",
      "dragstart",
      "keydown",
      "mousedown",
      "pointerdown",
      "contextmenu",
      "click",
    ]) {
      container.addEventListener(event, this.captureWriteEvent, true);
    }
    this.updatePresentationAttributes();
    this.scheduleStatus();
  }

  private assertWritable(structural = false): void {
    if (this.disposed) throw new Error("text_editor.disposed");
    if (this.readingMode || this.readonlyMode)
      throw new Error("text_editor.read_only");
    if (structural && this.presentation === "quick")
      throw new Error("text_editor.quick_structure_disabled");
  }

  private assertInsertable(elements: ElementData[]): void {
    this.assertWritable();
    if (
      this.presentation === "quick" &&
      !elements.every(
        (element) =>
          (element.type === undefined || element.type === "text") &&
          Object.keys(element).every(
            (key) => key === "type" || key === "value",
          ),
      )
    ) {
      throw new Error("text_editor.quick_structure_disabled");
    }
  }

  private captureCompositionStart = (): void => {
    this.composing = true;
    this.compositionEpoch++;
  };

  private captureCompositionEnd = (): void => {
    const epoch = this.compositionEpoch;
    requestAnimationFrame(() => {
      if (epoch !== this.compositionEpoch) return;
      this.commitChange("typing");
      this.composing = false;
      for (const resolve of this.compositionWaiters) resolve();
      this.compositionWaiters.clear();
    });
  };

  isComposing(): boolean {
    return this.composing;
  }

  waitForComposition(): Promise<void> {
    if (!this.composing || this.disposed) return Promise.resolve();
    return new Promise((resolve) => {
      this.compositionWaiters.add(resolve);
    });
  }

  mount(container: HTMLElement): void {
    if (this.disposed) throw new Error("text_editor.disposed");
    if (this.composing) throw new Error("text_editor.composition_in_progress");
    if (container !== this.container) container.append(this.container);
  }

  private captureWriteEvent = (event: Event): void => {
    if (this.presentation === "quick" && !this.readonlyMode) {
      const key = event instanceof KeyboardEvent ? event.key.toLowerCase() : "";
      const structuralShortcut =
        event instanceof KeyboardEvent &&
        (event.ctrlKey || event.metaKey) &&
        ((event.key.length === 1 &&
          !["a", "c", "x", "v", "z", "y", "f"].includes(key)) ||
          key === "enter");
      const structuralTarget =
        event.target instanceof Element &&
        event.target.closest(
          '.ce-resizer-selection, [class*="ce-table-tool__"], .ce-contextmenu',
        );
      const graphicDrag =
        event.type === "mousedown" &&
        event instanceof MouseEvent &&
        event.target instanceof HTMLCanvasElement &&
        this.engine.command.getPositionContextByEvent(event, {
          isMustDirectHit: true,
        })?.element?.type === ElementType.IMAGE;
      if (
        !["contextmenu", "drop", "dragstart"].includes(event.type) &&
        !structuralShortcut &&
        !structuralTarget &&
        !graphicDrag
      )
        return;
      event.preventDefault();
      event.stopImmediatePropagation();
      return;
    }
    if (!this.readingMode && !this.readonlyMode) return;
    if (
      ["mousedown", "pointerdown", "click", "contextmenu"].includes(event.type)
    )
      return;
    if (event instanceof KeyboardEvent) {
      const modifier = event.ctrlKey || event.metaKey;
      const key = event.key.toLowerCase();
      const writes = modifier
        ? [
            "x",
            "v",
            "z",
            "y",
            "b",
            "i",
            "u",
            "backspace",
            "delete",
            "enter",
          ].includes(key)
        : event.key.length === 1 ||
          ["Backspace", "Delete", "Enter"].includes(event.key);
      if (!writes) return;
    }
    event.preventDefault();
    event.stopImmediatePropagation();
  };

  private updatePresentationAttributes(): void {
    this.container.dataset.documentPresentation = this.presentation;
    this.container.classList.toggle("is-reading", this.readingMode);
    this.container.setAttribute(
      "aria-readonly",
      String(this.readingMode || this.readonlyMode),
    );
  }

  private engineFlow(content: FlowData): IEditorData {
    const usedIds = new Set<string>();
    visit(
      [...content.header, ...content.main, ...content.footer],
      (element) => {
        if (element.type !== "image" && element.id) usedIds.add(element.id);
      },
    );
    return {
      header: prepare(content.header, usedIds),
      main: prepare(content.main, usedIds),
      footer: prepare(content.footer, usedIds),
    } as IEditorData;
  }

  private liveIds(): Set<string> {
    const content = this.read();
    const ids = new Set<string>();
    visit(
      [...content.header, ...content.main, ...content.footer],
      (element) => {
        if (element.id) ids.add(element.id);
      },
    );
    return ids;
  }

  private commitChange(source: EditorChangeSource): void {
    if (this.disposed) return;
    const content = this.read();
    const fingerprint = JSON.stringify(content);
    // The engine's render listener is deferred. A synchronous command/input
    // boundary prevents toolbar edits from being merged into a typing undo step.
    if (fingerprint === this.contentFingerprint) return;
    this.contentFingerprint = fingerprint;
    this.contentGeneration++;
    this.config.onChange(content, source);
  }

  private clipboardFragment(text: string): ElementData[] | null {
    if (this.presentation === "quick") return null;
    const cached = localStorage.getItem(EDITOR_CLIPBOARD);
    if (!cached) return null;
    let payload: { text?: unknown; elementList?: unknown };
    try {
      payload = JSON.parse(cached);
    } catch {
      throw new Error("编辑器剪贴板格式损坏，已阻止粘贴。");
    }
    const normaliseNewlines = (value: string) =>
      value.replace(/\r\n|\r/g, "\n");
    if (
      typeof payload?.text !== "string" ||
      normaliseNewlines(payload.text) !== normaliseNewlines(text)
    )
      return null;
    if (!Array.isArray(payload.elementList))
      throw new Error("编辑器剪贴板缺少正文，已阻止粘贴。");
    // Reuse the native snapshot validator before any control, image or nested
    // payload reaches the engine renderer. Unknown extension versions stay raw.
    const validated = newDocument("Clipboard", {
      header: [],
      main: payload.elementList as ElementData[],
      footer: [],
    }).content;
    const elements = prepare(
      withoutAnnotationAnchors(validated, [...this.annotationIds]).main,
      this.liveIds(),
      true,
    );
    visit(elements, (element) => {
      delete element.trace;
    });
    this.rememberAttrs(elements);
    // This is only the engine's existing per-origin cache, never the OS clipboard.
    localStorage.setItem(
      EDITOR_CLIPBOARD,
      JSON.stringify({ ...payload, elementList: elements }),
    );
    return elements;
  }

  private warn(error: unknown): void {
    if (!this.disposed)
      this.config.onWarning?.(
        error instanceof Error ? error.message : String(error),
      );
  }

  private paste(event?: ClipboardEvent): { preventDefault: boolean } {
    if (this.disposed || this.readingMode || this.readonlyMode)
      return { preventDefault: true };
    this.commitChange("typing");
    if (!event?.clipboardData) {
      void this.pasteFromNavigator();
      return { preventDefault: true };
    }
    const data = event.clipboardData;
    const files = [...data.items]
      .filter((item) => item.kind === "file" && item.type.startsWith("image/"))
      .map((item) => item.getAsFile())
      .filter((file): file is File => Boolean(file));
    if (files.length) {
      void this.pasteImages(files);
      return { preventDefault: true };
    }
    const text = data.getData("text/plain") || data.getData("text");
    try {
      if (this.clipboardFragment(text)) {
        // Native cached paste inserts synchronously after this override returns.
        // Commit before the engine's deferred contentChange callback can label it typing.
        queueMicrotask(() => this.commitChange("command"));
        return { preventDefault: false };
      }
      this.pastePlainText(text, data.types.includes("text/html"));
    } catch (error) {
      this.warn(error);
    }
    return { preventDefault: true };
  }

  private pastePlainText(text: string, rich: boolean): void {
    if (rich) this.warn("外部富文本暂按纯文本粘贴，图片请使用插入图片");
    if (!text) return;
    const elements = newDocument("Clipboard", {
      header: [],
      main: [{ value: text }],
      footer: [],
    }).content.main;
    this.insert(elements);
  }

  private async pasteFromNavigator(): Promise<void> {
    try {
      if (!navigator.clipboard.read) {
        const text = await navigator.clipboard.readText();
        const elements = this.clipboardFragment(text);
        if (elements) this.insert(elements);
        else this.pastePlainText(text, false);
        return;
      }
      const items = await navigator.clipboard.read();
      let text = "";
      let rich = false;
      const images: Blob[] = [];
      for (const item of items) {
        rich ||= item.types.includes("text/html");
        if (item.types.includes("text/plain"))
          text = await (await item.getType("text/plain")).text();
        const imageType = item.types.find((type) => type.startsWith("image/"));
        if (imageType) images.push(await item.getType(imageType));
      }
      if (this.disposed || this.readonlyMode || this.readingMode) return;
      if (images.length) {
        await this.pasteImages(images);
        return;
      }
      const elements = this.clipboardFragment(text);
      if (elements) this.insert(elements);
      else this.pastePlainText(text, rich);
    } catch (error) {
      this.warn(error);
    }
  }

  private async pasteImages(blobs: Blob[]): Promise<void> {
    try {
      for (const blob of blobs) {
        if (this.disposed || this.readonlyMode || this.readingMode) return;
        if (
          !/^image\/(?:png|jpeg|webp)$/i.test(blob.type) ||
          blob.size > snapshotLimits.bytes / 2
        ) {
          throw new Error(
            "剪贴板图片仅支持不超过 16 MB 的 PNG、JPEG 或 WebP。",
          );
        }
        const value = await new Promise<string>((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(String(reader.result));
          reader.onerror = () => reject(new Error("无法读取剪贴板图片。"));
          reader.readAsDataURL(blob);
        });
        const image = new Image();
        await new Promise<void>((resolve, reject) => {
          image.onload = () => resolve();
          image.onerror = () => reject(new Error("无法解码剪贴板图片。"));
          image.src = value;
        });
        if (
          !image.naturalWidth ||
          !image.naturalHeight ||
          image.naturalWidth > 8192 ||
          image.naturalHeight > 8192 ||
          image.naturalWidth * image.naturalHeight > 16_000_000
        ) {
          throw new Error("剪贴板图片尺寸过大，请先缩小图片。");
        }
        const [width, height] = pageDimensions(this.page);
        const ratio = Math.min(
          1,
          (width - (this.page.margins[1] + this.page.margins[3]) * pxPerMm) /
            image.naturalWidth,
          (height - (this.page.margins[0] + this.page.margins[2]) * pxPerMm) /
            image.naturalHeight,
        );
        const elements = newDocument("Clipboard image", {
          header: [],
          footer: [],
          main: [
            {
              type: "image",
              value,
              width: image.naturalWidth * ratio,
              height: image.naturalHeight * ratio,
              imgDisplay: "inline",
            },
          ],
        }).content.main;
        this.insert(elements);
      }
    } catch (error) {
      this.warn(error);
    }
  }

  private rememberAttrs(content: FlowData | ElementData[]): void {
    const elements = Array.isArray(content)
      ? content
      : [...content.header, ...content.main, ...content.footer];
    visit(elements, (element) => {
      for (const key of Object.keys(element)) this.extraAttrs.add(key);
    });
  }

  private scheduleStatus = (): void => {
    if (this.disposed || this.pendingStatus) return;
    this.pendingStatus = true;
    queueMicrotask(() => {
      this.pendingStatus = false;
      if (!this.disposed) this.config.onStatus(this.getStatus());
    });
  };

  private leafId(event: MouseEvent): string | null {
    const anchor =
      event.target instanceof Element ? event.target.closest("a[href]") : null;
    let url = anchor?.getAttribute("href") || "";
    if (!url)
      url =
        this.engine.command.getPositionContextByEvent(event)?.element?.url ||
        "";
    return leafIdFromUrl(url);
  }

  private captureLeafMouseDown = (event: MouseEvent): void => {
    this.pendingLeaf = event.button === 0 ? this.leafId(event) : null;
    if (!this.pendingLeaf) return;
    // There is no hyperlink-open override in 1.0.5. Capture before the engine's
    // Ctrl-click handler so a local leaf can never reach window.open().
    event.preventDefault();
    event.stopImmediatePropagation();
  };

  private captureDocumentNavigation = (event: KeyboardEvent): void => {
    if (event.isComposing || this.composing || event.keyCode === 229) return;
    if (
      !event.shiftKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      (event.key === "ArrowLeft" || event.key === "ArrowRight") &&
      event.target instanceof HTMLTextAreaElement &&
      event.target.matches(".ce-inputarea")
    ) {
      const range = this.engine.command.getRange();
      if (
        range.startIndex >= 0 &&
        range.endIndex > range.startIndex &&
        !range.isCrossRowCol &&
        !range.tableId &&
        !this.rangeContext()?.isTable
      ) {
        // 1.0.5 advances past an expanded range before checking bounds. At the
        // document edge it leaves the entire selection active instead of collapsing.
        const index =
          event.key === "ArrowLeft" ? range.startIndex : range.endIndex;
        event.preventDefault();
        event.stopImmediatePropagation();
        this.engine.command.executeSetRange(index, index);
        this.scheduleStatus();
        return;
      }
    }
    if (
      !event.isComposing &&
      !event.shiftKey &&
      (event.ctrlKey || event.metaKey) &&
      event.key === "Enter"
    ) {
      event.preventDefault();
      event.stopImmediatePropagation();
      try {
        this.format("pageBreak");
      } catch (error) {
        this.warn(error);
      }
      return;
    }
    if (
      event.isComposing ||
      event.shiftKey ||
      !(event.ctrlKey || event.metaKey) ||
      !["Home", "End"].includes(event.key)
    )
      return;
    event.preventDefault();
    event.stopImmediatePropagation();
    this.engine.command.executeSetPositionContext({
      startIndex: 0,
      endIndex: 0,
    });
    this.engine.command.executeSetZone(EditorZone.MAIN);
    this.engine.command.executeFocus({
      position:
        event.key === "Home" ? LocationPosition.BEFORE : LocationPosition.AFTER,
    });
    this.scheduleStatus();
  };

  private captureLeafClick = (event: MouseEvent): void => {
    const id = this.leafId(event) || this.pendingLeaf;
    this.pendingLeaf = null;
    if (!id) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    this.config.onLeafOpen?.(id);
  };

  private captureObjectDoubleClick = (event: MouseEvent): void => {
    if (
      this.disposed ||
      event.button !== 0 ||
      !(event.target instanceof HTMLCanvasElement) ||
      !event.target.matches(".ce-page-container > canvas")
    )
      return;
    const hit = this.engine.command.getPositionContextByEvent(event, {
      isMustDirectHit: true,
    });
    const extension = hit?.element?.extension as
      | { kind?: string; version?: number }
      | undefined;
    if (
      !hit?.element?.id ||
      hit.element.type !== ElementType.IMAGE ||
      extension?.version !== 1 ||
      !["yichen.semantic", "yichen.ink", "yichen.ink-preview"].includes(
        extension.kind || "",
      )
    )
      return;
    // imageDblclick is notification-only in 1.0.5. Capture before the canvas
    // handler so a module object never falls through to its bitmap previewer.
    event.preventDefault();
    event.stopImmediatePropagation();
    if (
      this.readingMode ||
      this.readonlyMode ||
      this.presentation === "quick" ||
      !this.config.onObjectDoubleClick
    )
      return;
    try {
      const content = this.read();
      const matches: ElementData[] = [];
      visit(
        [...content.header, ...content.main, ...content.footer],
        (element) => {
          if (element.id === hit.element!.id) matches.push(element);
        },
      );
      if (
        matches.length !== 1 ||
        this.rangeContext()?.startElement.id !== hit.element.id
      ) {
        throw new Error("无法确认当前双击对象，请重新单击选择后再编辑。");
      }
      const element = matches[0];
      if (!element) throw new Error("text_editor.object_not_found");
      const canvas = event.target;
      const canvasBounds = canvas.getBoundingClientRect();
      const cssWidth = parseFloat(canvas.style.width);
      const cssHeight = parseFloat(canvas.style.height);
      const outerScaleX = canvasBounds.width / cssWidth;
      const outerScaleY = canvasBounds.height / cssHeight;
      const scale = this.engine.command.getOptions().scale || 1;
      const width = Number(element.width) * scale * outerScaleX;
      const height = Number(element.height) * scale * outerScaleY;
      const resizer = this.engine.command
        .getContainer()
        .querySelector<HTMLElement>(".ce-resizer-selection");
      let left: number;
      let top: number;
      if (
        resizer &&
        getComputedStyle(resizer).display !== "none" &&
        Math.abs(
          parseFloat(resizer.style.width) - Number(element.width) * scale,
        ) < 0.5 &&
        Math.abs(
          parseFloat(resizer.style.height) - Number(element.height) * scale,
        ) < 0.5
      ) {
        // The native selection rectangle already accounts for table fragments,
        // floating placement and page offsets. Its border is not image content.
        const selectedBounds = resizer.getBoundingClientRect();
        left = selectedBounds.left;
        top = selectedBounds.top;
      } else {
        const position = this.engine.command.getCursorPosition();
        if (
          !position ||
          position.pageNo !== hit.pageNo ||
          element.imgFloatPosition
        ) {
          throw new Error("无法可靠换算当前对象位置，未打开局部编辑。");
        }
        const [positionLeft, positionTop] = position.coordinate.leftTop;
        if (positionLeft === undefined || positionTop === undefined)
          throw new Error("text_editor.invalid_object_position");
        left = canvasBounds.left + positionLeft * outerScaleX;
        top = canvasBounds.top + (positionTop + position.ascent) * outerScaleY;
      }
      if (
        ![left, top, width, height].every(Number.isFinite) ||
        width <= 0 ||
        height <= 0 ||
        event.clientX < left - 1 ||
        event.clientX > left + width + 1 ||
        event.clientY < top - 1 ||
        event.clientY > top + height + 1
      ) {
        throw new Error("双击位置不在当前对象图形内，未打开局部编辑。");
      }
      const normalizedPoint = {
        x: Math.max(0, Math.min(1, (event.clientX - left) / width)),
        y: Math.max(0, Math.min(1, (event.clientY - top) / height)),
      };
      this.config.onObjectDoubleClick({
        element,
        pageNo: hit.pageNo,
        normalizedPoint,
        point: {
          x: normalizedPoint.x * Number(element.width),
          y: normalizedPoint.y * Number(element.height),
        },
        clientPoint: { x: event.clientX, y: event.clientY },
        bounds: { left, top, width, height },
      });
    } catch (error) {
      this.warn(error);
    }
  };

  dispose(): void {
    if (this.disposed) return;
    this.scaleFocusGuard?.stop();
    this.disposed = true;
    this.container.removeEventListener(
      "mousedown",
      this.captureLeafMouseDown,
      true,
    );
    this.container.removeEventListener(
      "keydown",
      this.captureDocumentNavigation,
      true,
    );
    this.container.removeEventListener("click", this.captureLeafClick, true);
    this.container.removeEventListener(
      "dblclick",
      this.captureObjectDoubleClick,
      true,
    );
    this.container.removeEventListener(
      "compositionstart",
      this.captureCompositionStart,
      true,
    );
    this.container.removeEventListener(
      "compositionend",
      this.captureCompositionEnd,
      true,
    );
    for (const resolve of this.compositionWaiters) resolve();
    this.compositionWaiters.clear();
    for (const event of [
      "beforeinput",
      "cut",
      "paste",
      "drop",
      "dragstart",
      "keydown",
      "mousedown",
      "pointerdown",
      "contextmenu",
      "click",
    ]) {
      this.container.removeEventListener(event, this.captureWriteEvent, true);
    }
    this.engine.destroy();
    this.container.replaceChildren();
  }

  read(): FlowData {
    const { data } = this.engine.command.getValue({
      extraPickAttrs: [...this.extraAttrs] as (keyof IElement)[],
    });
    return {
      header: restore((data.header || []) as ElementData[]),
      main: restore(data.main as ElementData[]),
      footer: restore((data.footer || []) as ElementData[]),
    };
  }

  setContent(content: FlowData): void {
    this.assertWritable();
    this.contentGeneration++;
    this.rememberAttrs(content);
    const command = this.engine.command;
    // setValue does not invalidate the previous glyph indices or table context.
    // Clear them before replacing arrays, including when the next view is readonly.
    command.executeBlur();
    command.executeSetPositionContext({ startIndex: 0, endIndex: 0 });
    command.executeSetZone(EditorZone.MAIN);
    command.executeSetValue(this.engineFlow(content), {
      isSetCursor: !this.readingMode && !this.readonlyMode,
    });
    this.rangeStyle = null;
    this.pageIndex = 1;
    this.contentFingerprint = JSON.stringify(this.read());
    this.scheduleStatus();
  }

  configurePage(page: PageSpec): void {
    this.assertWritable(true);
    this.page = clone(page);
    const [width, height] = pageDimensions(page);
    // Explicit oriented dimensions keep displayed top/right/bottom/left margins
    // stable; the engine's horizontal direction would rotate them.
    this.engine.command.executePaperSize(width, height);
    this.engine.command.executeSetPaperMargin(
      page.margins.map((mm) => mm * pxPerMm) as [
        number,
        number,
        number,
        number,
      ],
    );
    this.scheduleStatus();
  }

  private protectScaleFocus(): () => void {
    this.scaleFocusGuard?.stop();
    const doc = this.container.ownerDocument;
    const view = doc.defaultView;
    const input = this.container.querySelector<HTMLTextAreaElement>(".ce-inputarea");
    if (!view || !input) return () => undefined;
    let allowFocus = false;
    let timer: number | undefined;
    const focus = (event: FocusEvent) => {
      if (DocumentEditor.scaleFocusRestoring.has(doc)) return;
      const requested = allowFocus;
      allowFocus = false;
      if (event.target !== input || requested) return;
      const previous = event.relatedTarget;
      if (
        !(previous instanceof view.HTMLElement) ||
        !previous.isConnected ||
        previous.matches(":disabled") ||
        previous.closest("[inert]")
      ) return;
      DocumentEditor.scaleFocusRestoring.add(doc);
      try {
        previous.focus({ preventScroll: true });
      } finally {
        DocumentEditor.scaleFocusRestoring.delete(doc);
      }
    };
    const pointer = (event: PointerEvent) => {
      allowFocus = event.target instanceof view.Node && this.container.contains(event.target);
    };
    const key = (event: KeyboardEvent) => {
      allowFocus = event.key === "Tab" ||
        (event.target instanceof view.Node && this.container.contains(event.target));
    };
    const guard = {
      stop: () => {
        if (timer !== undefined) view.clearTimeout(timer);
        doc.removeEventListener("focusin", focus, true);
        doc.removeEventListener("pointerdown", pointer, true);
        doc.removeEventListener("keydown", key, true);
        if (this.scaleFocusGuard === guard) this.scaleFocusGuard = null;
      },
      allow: () => { allowFocus = true; },
    };
    this.scaleFocusGuard = guard;
    doc.addEventListener("focusin", focus, true);
    doc.addEventListener("pointerdown", pointer, true);
    doc.addEventListener("keydown", key, true);
    // The engine focuses its cursor both during scale and on its queued cursor turn.
    // Use that focus event's previous element, never a stale zoom-start target.
    return () => {
      if (this.scaleFocusGuard === guard) timer = view.setTimeout(guard.stop, 0);
    };
  }

  setScale(scale: number): void {
    const finish = this.protectScaleFocus();
    try {
      this.engine.command.executePageScale(Math.max(0.25, Math.min(3, scale)));
    } finally {
      finish();
    }
    this.scheduleStatus();
  }

  getPage(): PageSpec {
    return clone(this.page);
  }

  setReadingMode(reading: boolean): void {
    this.setPresentation(reading ? "read" : "full");
  }

  getPresentation(): DocumentEditorPresentation {
    return this.presentation;
  }

  setPresentation(presentation: DocumentEditorPresentation): void {
    assertDocumentEditorPresentation(presentation);
    if (this.disposed || presentation === this.presentation) return;
    if (this.composing) throw new Error("text_editor.composition_in_progress");
    this.commitChange("typing");
    this.presentation = presentation;
    this.readingMode = presentation === "read";
    this.applyMode();
  }

  setReadOnly(readonly: boolean): void {
    if (this.disposed || readonly === this.readonlyMode) return;
    this.commitChange("typing");
    this.readonlyMode = readonly;
    this.applyMode();
  }

  private applyMode(): void {
    // Canvas Editor clears the selection on mode changes. Restore that exact
    // range without replacing content or touching either history stack.
    const command = this.engine.command;
    const range = clone(command.getRange());
    this.engine.command.executeMode(
      this.readingMode || this.readonlyMode
        ? EditorMode.READONLY
        : EditorMode.EDIT,
    );
    if (range.startIndex >= 0 && range.endIndex >= range.startIndex) {
      command.executeSetPositionContext(range);
      command.executeReplaceRange(range);
    }
    this.updatePresentationAttributes();
    this.scheduleStatus();
  }

  format(action: string, value?: unknown): void {
    this.assertWritable(!["undo", "redo", "selectAll"].includes(action));
    this.commitChange("typing");
    this.focus();
    const command = this.engine.command;
    switch (action) {
      case "bold":
        command.executeBold();
        break;
      case "italic":
        command.executeItalic();
        break;
      case "underline":
        command.executeUnderline();
        break;
      case "strike":
      case "strikeout":
        command.executeStrikeout();
        break;
      case "font":
        command.executeFont(String(value));
        break;
      case "size":
      case "fontSize":
        command.executeSize(Math.max(5, Math.min(160, Number(value) || 16)));
        break;
      case "color":
        command.executeColor(value ? String(value) : null);
        break;
      case "highlight":
        command.executeHighlight(value ? String(value) : null);
        break;
      case "heading":
      case "title": {
        const index =
          typeof value === "number"
            ? value - 1
            : titleLevels.indexOf(value as TitleLevel);
        command.executeTitle(titleLevels[index] || null);
        break;
      }
      case "align":
      case "alignment":
      case "rowFlex":
        command.executeRowFlex(
          (
            {
              left: RowFlex.LEFT,
              center: RowFlex.CENTER,
              right: RowFlex.RIGHT,
              justify: RowFlex.JUSTIFY,
              alignment: RowFlex.ALIGNMENT,
            } as Record<string, RowFlex>
          )[String(value)] || RowFlex.LEFT,
        );
        break;
      case "ul":
      case "bulletList":
        command.executeList(ListType.UL, ListStyle.DISC);
        break;
      case "ol":
      case "numberedList":
        command.executeList(ListType.OL, ListStyle.DECIMAL);
        break;
      case "list":
        command.executeList(
          value === "ul" ? ListType.UL : value === "ol" ? ListType.OL : null,
          value === "ol" ? ListStyle.DECIMAL : ListStyle.DISC,
        );
        break;
      case "rowSpacing":
      case "rowMargin":
        command.executeRowMargin(
          Math.max(0.5, Math.min(4, Number(value) || 1.35)),
        );
        break;
      case "pageBreak":
      case "page-break": {
        const context = this.rangeContext();
        if (
          !context ||
          context.zone !== EditorZone.MAIN ||
          context.isTable ||
          context.startElement.control ||
          context.endElement.control
        ) {
          throw new Error(
            "分页符只能插入正文段落，请先将光标移出表格、控件、页眉或页脚。",
          );
        }
        // A trailing native break has no following row, so 1.0.5 does not
        // create the next physical page until a real paragraph is also added.
        command.executeInsertElementList(
          [
            { type: ElementType.PAGE_BREAK, value: "\n", rowMargin: 0 },
            { value: "\n" },
          ],
          {
            ignoreContextKeys: [
              "rowMargin",
              "listId",
              "listType",
              "listStyle",
              "listLevel",
              "titleId",
              "level",
              "title",
              "areaId",
              "area",
            ],
          },
        );
        break;
      }
      case "table":
      case "insertTable": {
        const config = value as { rows?: number; cols?: number } | undefined;
        command.executeInsertTable(
          Math.max(1, Math.min(30, Math.round(config?.rows || 3))),
          Math.max(1, Math.min(15, Math.round(config?.cols || 3))),
        );
        break;
      }
      case "tableRowAdd":
      case "table-row-add":
      case "row+":
        command.executeInsertTableBottomRow();
        break;
      case "tableColAdd":
      case "table-col-add":
      case "col+":
        command.executeInsertTableRightCol();
        break;
      case "tableRowDelete":
      case "table-row-delete":
        command.executeDeleteTableRow();
        break;
      case "tableColDelete":
      case "table-col-delete":
        command.executeDeleteTableCol();
        break;
      case "tableDelete":
      case "table-delete":
        command.executeDeleteTable();
        break;
      case "tableMerge":
      case "table-merge":
        command.executeMergeTableCell();
        break;
      case "tableUnmerge":
      case "table-unmerge":
        command.executeCancelMergeTableCell();
        break;
      case "undo":
        command.executeUndo();
        break;
      case "redo":
        command.executeRedo();
        break;
      case "selectAll":
        command.executeSelectAll();
        break;
      case "clearFormat":
        command.executeFormat();
        break;
      default:
        throw new Error(`Unsupported editor action: ${action}`);
    }
    this.commitChange("command");
    this.scheduleStatus();
  }

  insert(elements: ElementData[]): void {
    this.assertInsertable(elements);
    if (!elements.length) return;
    this.commitChange("typing");
    this.rememberAttrs(elements);
    this.focus();
    this.engine.command.executeInsertElementList(
      prepare(elements, this.liveIds()) as IElement[],
    );
    this.commitChange("command");
    this.scheduleStatus();
  }

  selection(): { elements: ElementData[]; text: string } {
    const context = this.rangeContext();
    return {
      elements: context
        ? restore(clone(context.selectionElementList) as ElementData[])
        : [],
      text: context?.selectionText || "",
    };
  }

  setAnnotationIds(ids: string[]): void {
    this.annotationIds = new Set(
      ids.filter((id) => typeof id === "string" && id.length > 0),
    );
  }

  private captureBodyRange(
    context: NonNullable<ReturnType<DocumentEditor["rangeContext"]>>,
    range: EngineRange,
  ): EngineRange {
    if (context.zone !== EditorZone.MAIN)
      throw new Error("当前操作暂仅支持正文，不支持页眉或页脚。");
    if (
      range.isCrossRowCol &&
      (!context.isTable ||
        range.startTrIndex === undefined ||
        range.startTdIndex === undefined ||
        range.startTrIndex !== range.endTrIndex ||
        range.startTdIndex !== range.endTdIndex)
    ) {
      throw new Error(
        "请在同一单元格内选择文字或放置光标，暂不支持跨单元格操作。",
      );
    }
    const captured: EngineRange = { ...range, zone: EditorZone.MAIN };
    if (context.isTable) {
      if ((this.positionContext.tablePath?.length || 0) > 1)
        throw new Error("当前原型暂不支持在嵌套表格中执行该操作。");
      const tableId =
        range.tableId ||
        this.positionContext.tableId ||
        context.tableElement?.id;
      if (!tableId || context.trIndex === null || context.tdIndex === null)
        throw new Error("无法确认当前单元格，请重新放置光标。");
      captured.tableId = tableId;
      captured.startTrIndex = captured.endTrIndex = context.trIndex;
      captured.startTdIndex = captured.endTdIndex = context.tdIndex;
    }
    return captured;
  }

  captureInsertionPoint(): InsertionPoint | null {
    this.assertWritable(true);
    if (this.disposed)
      throw new Error("正文编辑器已关闭，请重新选择插入位置。");
    if (this.readingMode || this.readonlyMode)
      throw new Error("只读状态不能插入内容。");
    const range = this.engine.command.getRange();
    const context = this.rangeContext();
    if (!context || !context.isCollapsed || range.startIndex !== range.endIndex)
      return null;
    if (context.startElement.control || context.endElement.control)
      throw new Error("当前原型暂不支持在控件内部插入活页引用。");
    const capturedRange = this.captureBodyRange(context, range);
    const token = Object.freeze({}) as InsertionPoint;
    this.insertionPoints.set(token, {
      fingerprint: JSON.stringify(this.read()),
      range: capturedRange,
      generation: this.contentGeneration,
    });
    return token;
  }

  insertAtPoint(token: InsertionPoint, elements: ElementData[]): FlowData {
    this.assertWritable(true);
    if (this.disposed)
      throw new Error("正文编辑器已关闭，请重新选择插入位置。");
    if (this.readingMode || this.readonlyMode)
      throw new Error("只读状态不能插入内容。");
    const captured = this.insertionPoints.get(token);
    if (!captured)
      throw new Error("插入位置已失效，请重新放置光标；草稿仍保留。");
    this.commitChange("typing");
    const before = this.read();
    if (
      captured.generation !== this.contentGeneration ||
      captured.fingerprint !== JSON.stringify(before)
    ) {
      throw new Error("正文或插入位置已变化，请重新放置光标；草稿仍保留。");
    }
    if (!prepare(elements).length)
      throw new Error("没有可插入的内容，未建立活页引用。");
    const command = this.engine.command;
    try {
      command.executeSetPositionContext({ startIndex: 0, endIndex: 0 });
      command.executeSetZone(EditorZone.MAIN);
      command.executeSetPositionContext(captured.range);
      command.executeReplaceRange(captured.range);
      this.insert(elements);
      const content = this.read();
      if (JSON.stringify(content) === captured.fingerprint)
        throw new Error("当前位置未能插入内容，请重新放置光标。");
      this.insertionPoints.delete(token);
      return content;
    } catch (error) {
      this.setContent(before);
      throw error;
    }
  }

  captureAnnotationSelection(): AnnotationSelection | null {
    this.assertWritable(true);
    if (this.disposed)
      throw new Error("正文编辑器已关闭，请重新选择要注释的文字。");
    if (this.readingMode || this.readonlyMode)
      throw new Error("只读状态不能新增文字注释。");
    const range = this.engine.command.getRange();
    const context = this.rangeContext();
    if (!context || context.isCollapsed || range.startIndex === range.endIndex)
      return null;
    const capturedRange = this.captureBodyRange(context, range);
    if (!context.selectionText?.trim())
      throw new Error("请先选择非空白的正文文字。");
    if (
      !annotationTextSelection(context.selectionElementList as ElementData[])
    ) {
      throw new Error(
        "注释暂仅支持正文文字；图片、控件及跨表格选择不在本次范围内。",
      );
    }
    const token = Object.freeze({
      quote: context.selectionText,
    }) as AnnotationSelection;
    this.annotationSelections.set(token, {
      fingerprint: JSON.stringify(this.read()),
      range: capturedRange,
      generation: this.contentGeneration,
    });
    return token;
  }

  addAnnotationAnchor(token: AnnotationSelection): {
    id: string;
    quote: string;
    content: FlowData;
  } {
    this.assertWritable(true);
    if (this.disposed)
      throw new Error("正文编辑器已关闭，请重新选择要注释的文字。");
    if (this.readingMode || this.readonlyMode)
      throw new Error("只读状态不能新增文字注释。");
    const captured = this.annotationSelections.get(token);
    if (!captured) throw new Error("这段文字的选择已失效，请重新选择。");
    this.commitChange("typing");
    const before = this.read();
    if (
      captured.generation !== this.contentGeneration ||
      captured.fingerprint !== JSON.stringify(before)
    ) {
      throw new Error("正文已修改，请重新选择注释位置；注释草稿仍保留。");
    }
    const command = this.engine.command;
    try {
      this.setContent(independentAnchorRuns(before));
      command.executeSetZone(EditorZone.MAIN);
      command.executeSetPositionContext(captured.range);
      command.executeReplaceRange(captured.range);
      const selected = this.rangeContext();
      if (selected?.selectionText !== token.quote || selected.isCollapsed) {
        throw new Error("正文位置已变化，请重新选择注释位置；注释草稿仍保留。");
      }
      const id = command.executeSetGroup();
      if (!id) throw new Error("无法建立文字注释，请重新选择正文文字。");
      const content = this.read();
      if (anchorState(content, id) !== "located")
        throw new Error("注释范围不连续，已取消建立位置绑定。");
      this.annotationSelections.delete(token);
      this.annotationIds.add(id);
      this.commitChange("command");
      this.scheduleStatus();
      return { id, quote: token.quote, content };
    } catch (error) {
      this.setContent(before);
      throw error;
    }
  }

  locateAnnotation(id: string): boolean {
    if (this.disposed || anchorState(this.read(), id) !== "located")
      return false;
    const command = this.engine.command;
    command.executeSetZone(EditorZone.MAIN);
    if (!command.getGroupRectList(id)?.length) return false;
    command.executeLocationGroup(id);
    this.scheduleStatus();
    return true;
  }

  locateElement(id: string): boolean {
    if (this.disposed || !id) return false;
    const content = this.read();
    const matches: {
      element: ElementData;
      zone: EditorZone;
      table?: { id: string; row: number; cell: number } | undefined;
      nested: boolean;
    }[] = [];
    const collect = (
      elements: ElementData[],
      zone: EditorZone,
      table?: { id: string; row: number; cell: number },
      nested = false,
    ) => {
      for (const element of elements) {
        const trace = element.trace as { type?: string }[] | undefined;
        if (
          element.hide ||
          (element.area as { hide?: boolean } | undefined)?.hide ||
          (element.control as { hide?: boolean } | undefined)?.hide ||
          trace?.at(-1)?.type === "deleted"
        )
          continue;
        const own = element.id === id;
        if (own) matches.push({ element, zone, table, nested });
        if (!own && Array.isArray(element.valueList))
          collect(element.valueList as ElementData[], zone, table, nested);
        const control = element.control as
          | { value?: ElementData[] }
          | undefined;
        if (!own && Array.isArray(control?.value))
          collect(control.value, zone, table, nested);
        if (Array.isArray(element.trList)) {
          const rows = element.trList as {
            tdList: { value: ElementData[] }[];
          }[];
          rows.forEach((row, ri) => {
            row.tdList.forEach((cell, ci) => {
              collect(
                cell.value,
                zone,
                element.id ? { id: element.id, row: ri, cell: ci } : undefined,
                nested || !!table || !element.id,
              );
            });
          });
        }
      }
    };
    collect(content.header, EditorZone.HEADER);
    collect(content.main, EditorZone.MAIN);
    collect(content.footer, EditorZone.FOOTER);
    const target = matches[0];
    if (
      matches.length !== 1 ||
      !target ||
      target.nested ||
      target.zone !== EditorZone.MAIN ||
      target.element.imgFloatPosition
    )
      return false;
    const extension = target.element.extension as
      | {
          kind?: string;
          version?: number;
          objectId?: string;
          anchorId?: string;
        }
      | undefined;
    const key =
      extension?.version !== 1
        ? null
        : extension.kind === "yichen.leaf-reference"
          ? "anchorId"
          : [
                "yichen.semantic",
                "yichen.symbol",
                "yichen.ink",
                "yichen.ink-preview",
              ].includes(extension.kind || "")
            ? "objectId"
            : null;
    const metadataIdentity = !!key && extension?.[key] === id;
    if (!metadataIdentity && target.element.type !== ElementType.IMAGE)
      return false;
    const imagesInStream = (elements: ElementData[]): ElementData[] => {
      const images: ElementData[] = [];
      const scan = (list: ElementData[]) => {
        for (const element of list) {
          if (element.type === ElementType.IMAGE) images.push(element);
          // A table is a separate native stream; do not count its cell images
          // when resolving an image in the surrounding body or parent cell.
          if (Array.isArray(element.valueList))
            scan(element.valueList as ElementData[]);
          const control = element.control as
            | { value?: ElementData[] }
            | undefined;
          if (Array.isArray(control?.value)) scan(control.value);
        }
      };
      scan(elements);
      return images;
    };
    let stream = content.main;
    if (!metadataIdentity && target.table) {
      const tables: ElementData[] = [];
      visit(content.main, (element) => {
        if (
          element.type === ElementType.TABLE &&
          element.id === target.table!.id
        )
          tables.push(element);
      });
      if (tables.length !== 1) return false;
      const rows = tables[0]!.trList as {
        tdList: { value: ElementData[] }[];
      }[];
      const cellStream =
        rows[target.table.row]?.tdList[target.table.cell]?.value;
      if (!Array.isArray(cellStream)) return false;
      stream = cellStream;
    }
    const images = metadataIdentity ? [] : imagesInStream(stream);
    const imageOrdinal = images.findIndex((element) => element.id === id) + 1;
    if (!metadataIdentity && !imageOrdinal) return false;
    const contains = (elements: ElementData[]): boolean => {
      if (!metadataIdentity)
        return imagesInStream(elements).length >= imageOrdinal;
      let found = false;
      visit(elements, (element) => {
        const ext = element.extension as Record<string, unknown> | undefined;
        if (
          ext?.version === 1 &&
          ext.kind === extension?.kind &&
          key &&
          ext[key] === id
        )
          found = true;
      });
      return found;
    };
    const command = this.engine.command;
    const base: EngineRange = { startIndex: 0, endIndex: 0 };
    if (target.table) {
      base.tableId = target.table.id;
      base.startTrIndex = base.endTrIndex = target.table.row;
      base.startTdIndex = base.endTdIndex = target.table.cell;
    }
    try {
      command.executeBlur();
      command.executeSetPositionContext({ startIndex: 0, endIndex: 0 });
      command.executeSetZone(EditorZone.MAIN);
      command.executeSetPositionContext(base);
      command.executeReplaceRange(base);
      const prefixContains = (length: number) =>
        contains(
          command.getSurroundElementList({
            direction: SurroundPosition.AFTER,
            length,
          }) as ElementData[],
        );
      // Prefix lengths refer to the current native stream, not serialized text
      // offsets. This API drops ordinary image IDs; image order plus the final
      // getRangeContext ID check resolves them without changing their payload.
      if (
        !metadataIdentity &&
        imagesInStream(
          command.getSurroundElementList({
            direction: SurroundPosition.AFTER,
            length: Number.MAX_SAFE_INTEGER,
          }) as ElementData[],
        ).length !== images.length
      )
        return false;
      if (!prefixContains(Number.MAX_SAFE_INTEGER)) return false;
      let low = 1,
        high = 1;
      while (!prefixContains(high)) {
        low = high + 1;
        high *= 2;
      }
      while (low < high) {
        const middle = Math.floor((low + high) / 2);
        if (prefixContains(middle)) high = middle;
        else low = middle + 1;
      }
      const range = { ...base, startIndex: low, endIndex: low };
      command.executeSetPositionContext(range);
      command.executeReplaceRange(range);
      if (this.rangeContext()?.startElement.id !== id) return false;
      command.executeFocus({ range });
      this.scheduleStatus();
      return true;
    } catch (error) {
      this.warn(error);
      return false;
    }
  }

  replaceSelection(elements: ElementData[]): void {
    this.assertInsertable(elements);
    if (elements.length) this.insert(elements);
    else if (!this.readingMode && !this.readonlyMode) {
      this.commitChange("typing");
      const range = this.engine.command.getRange();
      if (range.startIndex !== range.endIndex || range.isCrossRowCol)
        this.engine.command.executeBackspace();
      this.commitChange("command");
    }
  }

  updateElement(id: string, patch: Partial<ElementData>): void {
    this.assertWritable(true);
    this.commitChange("typing");
    for (const key of Object.keys(patch)) this.extraAttrs.add(key);
    const { id: _id, ...properties } = clone(patch);
    const extension = knownObjectExtension({ value: "", ...properties });
    if (extension) properties.extension = { ...extension, objectId: id };
    this.engine.command.executeUpdateElementById({
      id,
      properties: properties as Partial<IElement>,
    });
    this.commitChange("command");
    this.scheduleStatus();
  }

  get selectedElement(): ElementData | undefined {
    return this.getStatus().selectedElement;
  }

  focus(): void {
    if (this.readingMode || this.readonlyMode) return;
    this.scaleFocusGuard?.allow();
    const range = this.engine.command.getRange();
    this.engine.command.executeFocus(
      range.startIndex >= 0 && range.endIndex >= 0 ? { range } : undefined,
    );
  }

  find(text: string): void {
    this.engine.command.executeSearch(text || null);
    this.scheduleStatus();
  }
  nextMatch(): void {
    this.engine.command.executeSearchNavigateNext();
    this.scheduleStatus();
  }
  previousMatch(): void {
    this.engine.command.executeSearchNavigatePre();
    this.scheduleStatus();
  }
  replaceMatch(text: string, all = false): void {
    this.assertWritable();
    this.commitChange("typing");
    const info = this.engine.command.getSearchNavigateInfo();
    if (!info) return;
    this.engine.command.executeReplace(
      text,
      all ? undefined : { index: Math.max(0, info.index - 1) },
    );
    this.commitChange("command");
    this.scheduleStatus();
  }
  getSearchStatus() {
    return this.engine.command.getSearchNavigateInfo();
  }
  pageImages(): Promise<string[]> {
    return this.engine.command.getImage({
      mode: EditorMode.PRINT,
      pixelRatio: 1.5,
    });
  }

  async capturePdfPages(): Promise<readonly DocumentPdfPageInput[]> {
    if (this.disposed) throw new Error("text_editor.disposed");
    await this.waitForComposition();
    if (this.disposed) throw new Error("text_editor.disposed");
    const count = this.getStatus().pages;
    if (!count || count > PDF_EXPORT_MAX_PAGES) {
      throw new Error("text_editor.pdf_page_limit");
    }
    const generation = this.contentGeneration;
    const page = this.getPage();
    const images = await this.pageImages();
    if (
      this.disposed || this.contentGeneration !== generation ||
      JSON.stringify(page) !== JSON.stringify(this.page) || images.length !== count
    ) {
      throw new Error("text_editor.pdf_source_changed");
    }
    return documentPdfPagesFromImages(images, page);
  }

  readPhysicalPages(): FlowData[] {
    if (this.disposed)
      throw new Error("正文编辑器已关闭，无法读取已排版页面。");
    const pageCount = this.getStatus().pages;
    const tables = new Set<string>();
    const boundaries = (elements: ElementData[]): ElementData[] =>
      elements.flatMap((element) => {
        if (element.type === "pageBreak") {
          if (element.paperDirection)
            throw new Error(
              "当前原型暂不支持将含独立页面方向的文档固化为页组模板。",
            );
          return [];
        }
        if (
          Array.isArray(element.valueList) &&
          ["title", "list", "area", "hyperlink", "date"].includes(
            element.type || "",
          )
        ) {
          element.valueList = boundaries(element.valueList as ElementData[]);
          if (!(element.valueList as ElementData[]).length && !element.value)
            return [];
        }
        return [element];
      });
    return Array.from({ length: pageCount }, (_, pageNo) => {
      const { data } = this.engine.command.getValue({
        pageNo,
        extraPickAttrs: [...this.extraAttrs] as (keyof IElement)[],
      });
      const page: FlowData = {
        header: restore((data.header || []) as ElementData[]),
        main: boundaries(restore(data.main as ElementData[])),
        footer: restore((data.footer || []) as ElementData[]),
      };
      visit(page.main, (element) => {
        if (element.type === "table") {
          if (!element.id || tables.has(element.id)) {
            throw new Error(
              "当前引擎的逐页读取会重复完整跨页表格，暂不能将该文档固化为页组模板。请先拆开跨页表格。",
            );
          }
          tables.add(element.id);
        }
        if (
          element.type === "image" &&
          ["surround", "float-top", "float-bottom"].includes(
            String(element.imgDisplay),
          )
        ) {
          throw new Error(
            "浮动图片的视觉页与正文锚点页可能不同，当前原型暂不能将该文档固化为页组模板。",
          );
        }
      });
      return page;
    });
  }

  appendPhysicalPages(pages: FlowData[]): void {
    this.assertWritable(true);
    if (this.disposed) throw new Error("正文编辑器已关闭，无法追加页面。");
    if (this.readingMode || this.readonlyMode)
      throw new Error("只读状态不能追加页面。");
    if (!pages.length) throw new Error("页组模板至少需要一张物理页。");
    this.commitChange("typing");
    const before = this.read();
    const countBefore = this.getStatus().pages;
    const elements: ElementData[] = [];
    for (const page of pages) {
      if (
        JSON.stringify(page.header) !== JSON.stringify(before.header) ||
        JSON.stringify(page.footer) !== JSON.stringify(before.footer)
      ) {
        throw new Error(
          "当前引擎的页眉页脚由整份文档共享，不能只在追加页组中应用不同页眉页脚。",
        );
      }
      let hasBoundary = false;
      visit(page.main, (element) => {
        if (element.type === "pageBreak") hasBoundary = true;
        if (
          element.type === "image" &&
          ["surround", "float-top", "float-bottom"].includes(
            String(element.imgDisplay),
          )
        ) {
          throw new Error("当前原型暂不支持追加含浮动图片的页组模板。");
        }
      });
      if (hasBoundary)
        throw new Error(
          "模板的单页内容不能再包含分页符，请重新按物理页固化模板。",
        );
      const body = prepare(page.main);
      elements.push(
        { type: "pageBreak", value: "\n", rowMargin: 0 },
        ...(body.length ? body : [{ value: "\n" }]),
      );
    }
    this.rememberAttrs(elements);
    const command = this.engine.command;
    try {
      command.executeBlur();
      command.executeSetPositionContext({ startIndex: 0, endIndex: 0 });
      command.executeSetZone(EditorZone.MAIN);
      command.executeFocus({
        position: LocationPosition.AFTER,
        isMoveCursorToVisible: false,
      });
      command.executeAppendElementList(
        prepare(elements, this.liveIds()) as IElement[],
      );
      if (this.getStatus().pages !== countBefore + pages.length) {
        throw new Error(
          "模板内容在当前纸张与边距下无法保持每项恰好一张物理页，已取消追加。请重新固化或调整纸张。",
        );
      }
      this.commitChange("command");
      this.scheduleStatus();
    } catch (error) {
      this.setContent(before);
      throw error;
    }
  }

  async outline(): Promise<{ id: string; title: string; level: number }[]> {
    const catalog = await this.engine.command.getCatalog();
    const result: { id: string; title: string; level: number }[] = [];
    const collect = (items: NonNullable<typeof catalog>) => {
      for (const item of items) {
        result.push({
          id: item.id,
          title: item.name,
          level: Math.max(1, titleLevels.indexOf(item.level) + 1),
        });
        collect(item.subCatalog || []);
      }
    };
    collect(catalog || []);
    return result;
  }

  locateHeading(id: string): void {
    this.engine.command.executeSetZone(EditorZone.MAIN);
    this.engine.command.executeLocationCatalog(id);
    this.scheduleStatus();
  }

  private rangeContext(): ReturnType<Editor["command"]["getRangeContext"]> {
    const range = this.engine.command.getRange();
    if (range.startIndex < 0 || range.endIndex < range.startIndex) return null;
    try {
      return this.engine.command.getRangeContext();
    } catch (error) {
      // 1.0.5 dereferences glyph positions without bounds checks. Status/readonly
      // views should remain usable during an invalid or transitioning selection.
      if (error instanceof TypeError) return null;
      throw error;
    }
  }

  getStatus(): EditorStatus {
    const context = this.rangeContext();
    const selected = context?.startElement;
    const pages = Math.max(
      1,
      this.container.querySelectorAll(".ce-page-container > canvas").length,
    );
    const status = {
      pages,
      pageIndex: Math.max(
        1,
        Math.min(pages, context ? context.startPageNo + 1 : this.pageIndex),
      ),
      selectionText: context?.selectionText || "",
      bold: this.rangeStyle?.bold,
      italic: this.rangeStyle?.italic,
      underline: this.rangeStyle?.underline,
      size: this.rangeStyle?.size,
      font: this.rangeStyle?.font,
      heading: this.rangeStyle?.level,
      rowSpacing: this.rangeStyle?.rowMargin,
      strikeout: this.rangeStyle?.strikeout,
      color: this.rangeStyle?.color,
      highlight: this.rangeStyle?.highlight,
      align: this.rangeStyle?.rowFlex,
      listType: this.rangeStyle?.listType,
      inTable: !!context?.isTable,
      selectedElement: selected ? (clone(selected) as ElementData) : undefined,
    };
    for (const key of Object.keys(status) as (keyof typeof status)[]) {
      if (status[key] === undefined) Reflect.deleteProperty(status, key);
    }
    return status as EditorStatus;
  }
}
