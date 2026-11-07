import {
  createPlainTextEditorBuffer,
  type PlainTextEditorBuffer,
} from "../compat/plain.js";
import type {
  DeckElement,
  DeckPage,
  NativeDeckDocument,
  OfficeEditorState,
} from "../contracts/index.js";
import { OFFICE_BUDGETS } from "../contracts/models.js";
import { validateRasterAsset } from "./assets.js";

const clone = <T>(value: T): T => structuredClone(value);
const uid = (prefix: string) => `${prefix}-${crypto.randomUUID()}`;
export const DECK_PROFILE = Object.freeze({
  id: "yichen.finite-deck.basic",
  version: 1 as const,
  maxPages: OFFICE_BUDGETS.maxPages,
  shapes: ["rectangle", "ellipse", "line"] as const,
});

export function createDeckDocument(
  id = uid("deck"),
  title = "Untitled presentation",
): NativeDeckDocument {
  return {
    format: "yichen.office",
    formatVersion: 1,
    kind: "deck",
    id,
    title,
    assets: [],
    engine: { id: "yichen.finite-deck", version: "1.0.0", snapshotVersion: 1 },
    model: {
      width: 960,
      height: 540,
      pages: [
        {
          id: uid("page"),
          name: "Slide 1",
          background: "#ffffff",
          elements: [],
          notes: "",
        },
      ],
    },
  };
}

export function validateDeckDocument(doc: NativeDeckDocument): void {
  if (
    doc.kind !== "deck" ||
    doc.format !== "yichen.office" ||
    doc.formatVersion !== 1 ||
    doc.engine.id !== "yichen.finite-deck" ||
    doc.engine.version !== "1.0.0" ||
    doc.engine.snapshotVersion !== 1
  )
    throw new Error("deck.unsupported_version");
  if (
    !doc.id ||
    !Number.isFinite(doc.model.width) ||
    !Number.isFinite(doc.model.height) ||
    doc.model.width < 1 ||
    doc.model.height < 1 ||
    doc.model.width > 8192 ||
    doc.model.height > 8192 ||
    doc.model.pages.length < 1 ||
    doc.model.pages.length > OFFICE_BUDGETS.maxPages
  )
    throw new Error("deck.invalid_pages");
  const ids = new Set<string>(),
    assets = new Set(doc.assets.map((a) => a.id));
  const color = (value: string) =>
    /^#[\da-f]{6}$/i.test(value) || value === "transparent";
  let textSize = 0;
  for (const page of doc.model.pages) {
    if (
      !page.id ||
      ids.has(page.id) ||
      !color(page.background) ||
      page.elements.length > OFFICE_BUDGETS.maxElementsPerPage
    )
      throw new Error("deck.invalid_page");
    ids.add(page.id);
    textSize += page.notes.length;
    for (const el of page.elements) {
      if (
        !el.id ||
        ids.has(el.id) ||
        [el.x, el.y, el.width, el.height, el.rotation, el.opacity].some(
          (v) => !Number.isFinite(v),
        ) ||
        el.width < 1 ||
        el.height < 1 ||
        el.width > 32768 ||
        el.height > 32768 ||
        Math.abs(el.x) > 32768 ||
        Math.abs(el.y) > 32768 ||
        el.opacity < 0 ||
        el.opacity > 1
      )
        throw new Error("deck.invalid_element");
      ids.add(el.id);
      if (el.type === "text") {
        textSize += el.text.length;
        if (
          el.text.includes("\0") ||
          !color(el.color) ||
          !Number.isFinite(el.fontSize) ||
          el.fontSize < 1 ||
          el.fontSize > 400 ||
          !["left", "center", "right"].includes(el.align) ||
          !["top", "middle", "bottom"].includes(el.verticalAlign) ||
          el.fontFamily.length > 128
        )
          throw new Error("deck.invalid_text");
      } else if (el.type === "image") {
        if (!assets.has(el.assetId) || !["contain", "cover"].includes(el.fit))
          throw new Error("deck.invalid_image");
      } else if (el.type === "shape") {
        if (
          !DECK_PROFILE.shapes.includes(el.shape) ||
          !color(el.fill) ||
          !color(el.stroke) ||
          !Number.isFinite(el.strokeWidth) ||
          el.strokeWidth < 0 ||
          el.strokeWidth > 100
        )
          throw new Error("deck.invalid_shape");
      } else throw new Error("deck.unknown_element");
    }
  }
  if (
    textSize > OFFICE_BUDGETS.maxTextCharacters ||
    new TextEncoder().encode(JSON.stringify(doc)).length >
      OFFICE_BUDGETS.maxNativeBytes
  )
    throw new Error("deck.budget_exceeded");
  if (
    doc.assets.length > OFFICE_BUDGETS.maxAssets ||
    doc.assets.reduce((s, a) => s + a.byteLength, 0) >
      OFFICE_BUDGETS.maxTotalAssetBytes
  )
    throw new Error("deck.asset_budget");
  if (assets.size !== doc.assets.length)
    throw new Error("deck.duplicate_asset");
  let totalPixels = 0;
  for (const asset of doc.assets) {
    const size = validateRasterAsset(asset);
    totalPixels += size.width * size.height;
    if (totalPixels > OFFICE_BUDGETS.maxTotalAssetPixels)
      throw new Error("deck.asset_pixel_budget");
  }
}

type Editing = {
  pageId: string;
  elementId: string | null;
  base: NativeDeckDocument;
  buffer: PlainTextEditorBuffer;
  unsubscribe: () => void;
};

/** A text session uses the existing plain tool. Its transaction enters deck history once. */
export class DeckController {
  private document: NativeDeckDocument;
  private past: NativeDeckDocument[] = [];
  private future: NativeDeckDocument[] = [];
  private editing: Editing | null = null;
  private generation = 0;
  private savedGeneration = 0;
  private disposed = false;
  private listeners = new Set<() => void>();
  readOnly: boolean;
  pageId: string;
  selectedIds: string[] = [];

  constructor(
    document: NativeDeckDocument,
    readOnly = false,
    initialGeneration = 0,
    initialDirty = false,
  ) {
    if (!Number.isSafeInteger(initialGeneration) || initialGeneration < 0)
      throw new Error("deck.invalid_generation");
    validateDeckDocument(document);
    const firstPage = document.model.pages[0];
    if (!firstPage) throw new Error("deck.page_not_found");
    this.document = clone(document);
    this.readOnly = readOnly;
    this.pageId = firstPage.id;
    this.generation = initialGeneration;
    this.savedGeneration = initialDirty
      ? initialGeneration - 1
      : initialGeneration;
  }
  getState(): OfficeEditorState {
    return {
      generation: this.generation,
      dirty: this.generation > this.savedGeneration,
      readOnly: this.readOnly,
      composing: this.editing?.buffer.isComposing() ?? false,
      canUndo: this.editing?.buffer.canUndo() || this.past.length > 0,
      canRedo: this.editing?.buffer.canRedo() || this.future.length > 0,
      disposed: this.disposed,
    };
  }
  subscribe(listener: () => void) {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }
  private notify() {
    for (const listener of this.listeners) listener();
  }
  private writable() {
    if (this.disposed) throw new Error("deck.disposed");
    if (this.readOnly) throw new Error("deck.read_only");
    if (this.editing?.buffer.isComposing())
      throw new Error("deck.composition_in_progress");
  }
  read(): NativeDeckDocument {
    if (this.disposed) throw new Error("deck.disposed");
    const doc = clone(this.document),
      edit = this.editing;
    return edit
      ? {
          ...doc,
          model: {
            ...doc.model,
            pages: doc.model.pages.map((p) =>
              p.id !== edit.pageId
                ? p
                : edit.elementId === null
                  ? { ...p, notes: edit.buffer.getSnapshot().content.text }
                  : {
                      ...p,
                      elements: p.elements.map((el) =>
                        el.id === edit.elementId && el.type === "text"
                          ? {
                              ...el,
                              text: edit.buffer.getSnapshot().content.text,
                            }
                          : el,
                      ),
                    },
            ),
          },
        }
      : doc;
  }
  page(): DeckPage {
    return this.read().model.pages.find((p) => p.id === this.pageId)!;
  }
  private record(before: NativeDeckDocument) {
    this.past.push(before);
    let bytes = this.past.reduce((n, d) => n + JSON.stringify(d).length * 2, 0);
    while (
      this.past.length > 1 &&
      (this.past.length > 80 || bytes > 48 * 1024 * 1024)
    )
      bytes -= JSON.stringify(this.past.shift()).length * 2;
    this.future = [];
  }
  change(update: (document: NativeDeckDocument) => NativeDeckDocument) {
    this.writable();
    this.finishText();
    const next = update(clone(this.document));
    validateDeckDocument(next);
    if (JSON.stringify(next) === JSON.stringify(this.document)) return;
    this.record(this.document);
    this.document = clone(next);
    this.generation++;
    this.notify();
  }
  updatePage(update: (page: DeckPage) => DeckPage) {
    this.change((doc) => ({
      ...doc,
      model: {
        ...doc.model,
        pages: doc.model.pages.map((page) =>
          page.id === this.pageId ? update(page) : page,
        ),
      },
    }));
  }
  rename(title: string) {
    if (typeof title !== "string" || title.length > 256 || title.includes("\0"))
      throw new Error("deck.invalid_title");
    this.change((doc) => ({ ...doc, title }));
  }
  selectPage(id: string) {
    if (this.editing?.buffer.isComposing())
      throw new Error("deck.composition_in_progress");
    this.finishText();
    if (!this.document.model.pages.some((p) => p.id === id))
      throw new Error("deck.page_not_found");
    this.pageId = id;
    this.selectedIds = [];
    this.notify();
  }
  select(ids: string[]) {
    this.selectedIds = ids.filter((id) =>
      this.page().elements.some((e) => e.id === id),
    );
    this.notify();
  }
  addPage() {
    const page: DeckPage = {
      id: uid("page"),
      name: `Slide ${this.document.model.pages.length + 1}`,
      background: "#ffffff",
      elements: [],
      notes: "",
    };
    this.change((doc) => ({
      ...doc,
      model: { ...doc.model, pages: [...doc.model.pages, page] },
    }));
    this.pageId = page.id;
    this.selectedIds = [];
    this.notify();
  }
  duplicatePage() {
    const source = this.page(),
      page = {
        ...clone(source),
        id: uid("page"),
        name: `${source.name} copy`,
        elements: source.elements.map((el) => ({
          ...clone(el),
          id: uid(el.type),
        })),
      };
    this.change((doc) => {
      const pages = [...doc.model.pages],
        at = pages.findIndex((p) => p.id === this.pageId);
      pages.splice(at + 1, 0, page);
      return { ...doc, model: { ...doc.model, pages } };
    });
    this.pageId = page.id;
    this.selectedIds = [];
    this.notify();
  }
  movePage(delta: number) {
    this.change((doc) => {
      const pages = [...doc.model.pages],
        from = pages.findIndex((p) => p.id === this.pageId),
        to = Math.max(0, Math.min(pages.length - 1, from + delta)),
        page = pages[from];
      if (!page) throw new Error("deck.page_not_found");
      pages.splice(from, 1);
      pages.splice(to, 0, page);
      return { ...doc, model: { ...doc.model, pages } };
    });
  }
  deletePage() {
    if (this.document.model.pages.length === 1) return;
    const at = this.document.model.pages.findIndex((p) => p.id === this.pageId);
    this.change((doc) => ({
      ...doc,
      model: {
        ...doc.model,
        pages: doc.model.pages.filter((p) => p.id !== this.pageId),
      },
    }));
    const nextPage =
      this.document.model.pages[
        Math.min(at, this.document.model.pages.length - 1)
      ];
    if (!nextPage) throw new Error("deck.page_not_found");
    this.pageId = nextPage.id;
    this.selectedIds = [];
    this.notify();
  }
  addElement(type: "text" | "rectangle" | "ellipse" | "line") {
    const base = {
      id: uid(type),
      x: 80,
      y: 80,
      width: type === "text" ? 400 : 200,
      height: type === "line" ? 1 : 120,
      rotation: 0,
      opacity: 1,
    };
    const element: DeckElement =
      type === "text"
        ? {
            ...base,
            type: "text",
            text: "Text",
            fontFamily: "Arial",
            fontSize: 32,
            color: "#223038",
            bold: false,
            italic: false,
            underline: false,
            align: "left",
            verticalAlign: "top",
          }
        : {
            ...base,
            type: "shape",
            shape: type,
            fill: "#d8ece8",
            stroke: "#286d68",
            strokeWidth: 2,
          };
    this.updatePage((page) => ({
      ...page,
      elements: [...page.elements, element],
    }));
    this.select([element.id]);
  }
  patchElements(patch: Partial<DeckElement>) {
    this.updatePage((page) => ({
      ...page,
      elements: page.elements.map((el) =>
        this.selectedIds.includes(el.id)
          ? ({ ...el, ...patch, id: el.id, type: el.type } as DeckElement)
          : el,
      ),
    }));
  }
  deleteElements() {
    this.updatePage((page) => ({
      ...page,
      elements: page.elements.filter((el) => !this.selectedIds.includes(el.id)),
    }));
    this.selectedIds = [];
    this.notify();
  }
  duplicateElements() {
    const selected = this.page()
      .elements.filter((el) => this.selectedIds.includes(el.id))
      .map((el) => ({
        ...clone(el),
        id: uid(el.type),
        x: el.x + 20,
        y: el.y + 20,
      }));
    this.updatePage((page) => ({
      ...page,
      elements: [...page.elements, ...selected],
    }));
    this.select(selected.map((el) => el.id));
  }
  layer(direction: "front" | "back" | "forward" | "backward") {
    this.updatePage((page) => {
      const selected = page.elements.filter((e) =>
          this.selectedIds.includes(e.id),
        ),
        rest = page.elements.filter((e) => !this.selectedIds.includes(e.id));
      if (direction === "front")
        return { ...page, elements: [...rest, ...selected] };
      if (direction === "back")
        return { ...page, elements: [...selected, ...rest] };
      const elements = [...page.elements],
        increment = direction === "forward" ? 1 : -1;
      const indexes = elements
        .map((e, i) => (this.selectedIds.includes(e.id) ? i : -1))
        .filter((i) => i >= 0);
      for (const at of increment > 0 ? indexes.reverse() : indexes) {
        const to = at + increment,
          current = elements[at],
          neighbor = elements[to];
        if (current && neighbor && !this.selectedIds.includes(neighbor.id)) {
          elements[at] = neighbor;
          elements[to] = current;
        }
      }
      return { ...page, elements };
    });
  }
  align(axis: "left" | "center" | "right" | "top" | "middle" | "bottom") {
    const { width, height } = this.document.model;
    this.updatePage((page) => ({
      ...page,
      elements: page.elements.map((el) =>
        !this.selectedIds.includes(el.id)
          ? el
          : {
              ...el,
              x:
                axis === "left"
                  ? 0
                  : axis === "center"
                    ? (width - el.width) / 2
                    : axis === "right"
                      ? width - el.width
                      : el.x,
              y:
                axis === "top"
                  ? 0
                  : axis === "middle"
                    ? (height - el.height) / 2
                    : axis === "bottom"
                      ? height - el.height
                      : el.y,
            },
      ),
    }));
  }
  beginText(elementId: string): PlainTextEditorBuffer {
    this.writable();
    if (this.editing?.elementId === elementId) return this.editing.buffer;
    this.finishText();
    const el = this.page().elements.find((e) => e.id === elementId);
    if (el?.type !== "text") throw new Error("deck.not_text");
    const buffer = createPlainTextEditorBuffer({
      editorId: `deck-${elementId}`,
      initialText: el.text,
      maxContentBytes: 4 * 1024 * 1024,
    });
    const base = this.document;
    this.editing = {
      pageId: this.pageId,
      elementId,
      base,
      buffer,
      unsubscribe: buffer.subscribe(() => {
        this.generation++;
        this.notify();
      }),
    };
    this.notify();
    return buffer;
  }
  beginNotes(): PlainTextEditorBuffer {
    this.writable();
    if (this.editing?.elementId === null) return this.editing.buffer;
    this.finishText();
    const buffer = createPlainTextEditorBuffer({
      editorId: `deck-notes-${this.pageId}`,
      initialText: this.page().notes,
      maxContentBytes: 4 * 1024 * 1024,
    });
    this.editing = {
      pageId: this.pageId,
      elementId: null,
      base: this.document,
      buffer,
      unsubscribe: buffer.subscribe(() => {
        this.generation++;
        this.notify();
      }),
    };
    this.notify();
    return buffer;
  }
  activeText() {
    return this.editing;
  }
  setComposing(value: boolean) {
    this.editing?.buffer.setComposing(value);
    this.notify();
  }
  finishText() {
    const edit = this.editing;
    if (!edit) return;
    if (edit.buffer.isComposing())
      throw new Error("deck.composition_in_progress");
    const next = this.read();
    validateDeckDocument(next);
    edit.unsubscribe();
    this.editing = null;
    if (JSON.stringify(next) !== JSON.stringify(edit.base)) {
      this.record(edit.base);
      this.document = next;
    }
    this.notify();
  }
  async flush() {
    if (this.disposed) throw new Error("deck.disposed");
    await this.editing?.buffer.waitForComposition();
    if (this.disposed) throw new Error("deck.disposed");
    this.finishText();
    return { generation: this.generation, document: this.read() };
  }
  undo() {
    this.writable();
    if (this.editing?.buffer.canUndo()) {
      this.editing.buffer.undo();
      return;
    }
    this.finishText();
    const doc = this.past.pop();
    if (!doc) return;
    this.future.push(this.document);
    this.document = doc;
    this.generation++;
    this.restorePage();
    this.notify();
  }
  redo() {
    this.writable();
    if (this.editing?.buffer.canRedo()) {
      this.editing.buffer.redo();
      return;
    }
    this.finishText();
    const doc = this.future.pop();
    if (!doc) return;
    this.past.push(this.document);
    this.document = doc;
    this.generation++;
    this.restorePage();
    this.notify();
  }
  private restorePage() {
    if (!this.document.model.pages.some((p) => p.id === this.pageId)) {
      const first = this.document.model.pages[0];
      if (!first) throw new Error("deck.page_not_found");
      this.pageId = first.id;
    }
    this.selectedIds = [];
  }
  acknowledgeSaved(generation: number) {
    if (
      Number.isSafeInteger(generation) &&
      generation >= 0 &&
      generation <= this.generation
    )
      this.savedGeneration = Math.max(this.savedGeneration, generation);
    this.notify();
  }
  setReadOnly(value: boolean) {
    if (this.editing?.buffer.isComposing())
      throw new Error("deck.composition_in_progress");
    this.finishText();
    this.readOnly = value;
    this.notify();
  }
  dispose() {
    this.editing?.buffer.setComposing(false);
    this.editing?.unsubscribe();
    this.editing = null;
    this.disposed = true;
    this.listeners.clear();
    this.past = [];
    this.future = [];
  }
}
