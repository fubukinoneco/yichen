import { createElement } from "react";
import { createRoot } from "react-dom/client";
import { openOriginalDocumentSession } from "../../src/tools/document-capabilities/original-document-session.js";
import { OriginalDocumentView } from "../../src/tools/document-capabilities/original-document-view.js";
import type { DocumentReaderAnchor, DocumentReaderSession } from "../../src/tools/document-reader/document-reader.js";
import type { NativeWorkbookEditor } from "../../src/tools/office/workbook/editor.js";
import { requireStandardTextEditorTool } from "../../src/tools/standard-tools/text-editor.js";

const handles = new Map<string, NativeWorkbookEditor>();
function handle(id: string): NativeWorkbookEditor {
  const editor = handles.get(id);
  if (!editor) throw new Error(`Unknown toolbar fixture: ${id}`);
  return editor;
}

Object.assign(window, {
  workbookToolbar: {
    async create() {
      const workbook =
        await requireStandardTextEditorTool().loadOfficeWorkbook();
      for (const id of ["first", "second"]) {
        const editor = await workbook.createWorkbookEditor({
          document: workbook.createWorkbookDocument({
            id: `toolbar-${id}`,
            title: id,
          }),
        });
        handles.set(id, editor);
        const container = document.getElementById(id);
        if (!container) throw new Error(`Missing toolbar container: ${id}`);
        editor.mount(container);
      }
    },
    select(id: string, range: string) {
      handle(id).select("sheet-1", range);
    },
    begin(id: string, range: string) {
      handle(id).select("sheet-1", range);
      return handle(id).startEditing();
    },
    async paste(id: string, range: string, value: string) {
      const editor = handle(id);
      editor.select("sheet-1", range);
      const clipboard = navigator.clipboard;
      const read = Object.getOwnPropertyDescriptor(clipboard, "read");
      const readText = Object.getOwnPropertyDescriptor(clipboard, "readText");
      Object.defineProperties(clipboard, {
        read: { configurable: true, value: async () => [new ClipboardItem({ "text/plain": new Blob([value], { type: "text/plain" }) })] },
        readText: { configurable: true, value: async () => value },
      });
      try { await editor.paste(); }
      finally {
        for (const [name, descriptor] of [["read", read], ["readText", readText]] as const) {
          if (descriptor) Object.defineProperty(clipboard, name, descriptor);
          else Reflect.deleteProperty(clipboard, name);
        }
      }
    },
    async snapshot(id: string, row = 1, column = 0) {
      const editor = handle(id);
      const snapshot = await editor.flush();
      const cell =
        snapshot.document.model.sheets["sheet-1"]?.cellData?.[row]?.[column];
      const style =
        typeof cell?.s === "string"
          ? snapshot.document.model.styles?.[cell.s]
          : cell?.s;
      return {
        document: snapshot.document,
        generation: snapshot.generation,
        state: editor.getState(),
        cell,
        style,
      };
    },
    remount(id: string) {
      const editor = handle(id);
      editor.unmount();
      const container = document.getElementById(id);
      if (!container) throw new Error(`Missing toolbar container: ${id}`);
      editor.mount(container);
    },
    dispose() {
      for (const editor of handles.values()) editor.dispose();
      handles.clear();
    },
  },
  readerReview: {
    async mount() {
      const container = document.getElementById("reader");
      if (!container) throw new Error("Missing reader container");
      const source = await openOriginalDocumentSession({
        source: { sourceId: "review-pdf", displayName: "review.pdf", baselineId: "initial", writeSupported: false },
        bytes: new TextEncoder().encode("%PDF-1.7\n"),
      });
      const anchor = (index: number): DocumentReaderAnchor => ({ version: 1, kind: "page", index });
      const read: DocumentReaderSession["read"] = async (at) => ({ anchor: at, title: null, text: `Fixture page ${at.index + 1}`, sanitizedHtml: null });
      let release!: () => void;
      const resume = new Promise<void>(resolve => { release = resolve; });
      let opens = 0, failedPageAttempts = 0;
      let abortedRetry = false;
      const reader: DocumentReaderSession = {
        snapshot: () => ({ title: "Review PDF", format: "pdf", fingerprint: "fixture", pageCount: 3,
          outline: [0, 1, 2].map(index => ({ anchor: anchor(index), label: `Outline ${index + 1}`, level: 0 })) }),
        read,
        renderPdfPage: async (canvas, at, _scale, signal) => {
          if (at.index === 1) {
            if (++failedPageAttempts === 1) throw new Error("Page 2 fixture failure");
            if (failedPageAttempts === 2) {
              await resume;
              abortedRetry = signal?.aborted === true;
            }
          }
          canvas.width = 2; canvas.height = 2;
          const context = canvas.getContext("2d")!;
          context.fillStyle = at.index === 2 ? "#008000" : "#ff0000";
          context.fillRect(0, 0, 2, 2);
          return read(at);
        },
        search: async () => [],
        dispose: async () => {},
      };
      const session = { ...source, getReader: async () => {
        if (++opens === 1) throw new Error("File open fixture failure");
        return reader;
      } };
      Object.assign(this, { release, state: () => ({ opens, failedPageAttempts, abortedRetry }) });
      createRoot(container).render(createElement(OriginalDocumentView, { session, presentation: "read" }));
    },
  },
});
