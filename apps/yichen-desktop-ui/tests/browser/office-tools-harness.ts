import type { OfficeEditorHandle } from "../../src/tools/office/contracts/editor.js";
import {
  encodeNativeOfficeDocument,
  readNativeOfficeBytes,
} from "../../src/tools/office/index.js";
import type { NativeWorkbookEditor } from "../../src/tools/office/workbook/editor.js";
import { requireStandardTextEditorTool } from "../../src/tools/standard-tools/text-editor.js";

const tool = requireStandardTextEditorTool();
let first: NativeWorkbookEditor;
let second: NativeWorkbookEditor;
let deck: OfficeEditorHandle<"deck">;

Object.assign(window, {
  officeProduction: {
    tool,
    async create() {
      const workbook = await tool.loadOfficeWorkbook();
      first = await workbook.createWorkbookEditor({
        document: workbook.createWorkbookDocument({
          id: "production-book-one",
          title: "Book One",
        }),
      });
      second = await workbook.createWorkbookEditor({
        document: workbook.createWorkbookDocument({
          id: "production-book-two",
          title: "Book Two",
        }),
      });
      first.mount(document.querySelector<HTMLElement>("#book-one")!);
      second.mount(document.querySelector<HTMLElement>("#book-two")!);
      const slides = await tool.loadOfficeDeck();
      const deckDocument = slides.createDeckDocument(
        "production-deck",
        "Deck One",
      );
      const controller = new slides.DeckController(deckDocument);
      controller.addElement("text");
      deck = await slides.createDeckEditor({ document: controller.read() });
      controller.dispose();
      deck.mount(document.querySelector<HTMLElement>("#deck")!);
    },
    async exercise() {
      const sheet = first.read().model.sheetOrder[0]!;
      first.setValues(sheet, "A1:B1", [[3, { f: "=A1*2" }]]);
      await first.flush();
      first.rename("Renamed Book");
      const renamed = first.read();
      await first.undo();
      const undone = first.read();
      await first.redo();
      const snapshot = await first.flush(),
        reopened = readNativeOfficeBytes(
          encodeNativeOfficeDocument(snapshot.document),
        );
      first.setReadOnly(true);
      let denied = false;
      try {
        first.rename("Forbidden");
      } catch {
        denied = true;
      }
      first.setReadOnly(false);
      deck.rename("Renamed Deck");
      await deck.undo();
      const deckUndone = deck.read().title;
      await deck.redo();
      const io = await tool.loadOfficeExchange();
      const losses = io.inspectXlsxExport(snapshot.document);
      const exported = await io.exportXlsx(snapshot.document, {
        consent: { acceptedLossCodes: losses.map((loss) => loss.code) },
      });
      const imported = await io.importXlsx("worker-copy.xlsx", exported.bytes);
      return {
        renamedTitle: renamed.title,
        renamedEngineName: renamed.model.name,
        undoneTitle: undone.title,
        reopened,
        denied,
        otherTitle: second.read().title,
        otherCanUndo: second.getState().canUndo,
        deckUndone,
        deckTitle: deck.read().title,
        imported: imported.document,
        outputBytes: exported.bytes.byteLength,
      };
    },
    async exercisePaged(bytes: number[]) {
      const io = await tool.loadOfficeExchange();
      const imported = await io.importDocx(
        "paged-fixture.docx",
        new Uint8Array(bytes),
      );
      const before = imported.source.bytes.slice();
      const converted = await io.createPagedDocumentFromOfficeText(imported, {
        title: "Paged copy",
      });
      const native = await import(
        "../../src/tools/document-core/document-model.js"
      );
      const reopened = native.decodeNative(
        native.encodeNative(converted.document),
      );
      const rejected: string[] = [];
      for (const html of [
        '<p>Bad source</p><img src="https://example.invalid/private.png">',
        '<p>Bad structure</p><audio src="data:audio/ogg;base64,T2dnUw=="></audio>',
        "x".repeat(io.DOCX_MAX_HTML_BYTES + 1),
      ]) {
        try {
          await io.createPagedDocumentFromOfficeText({
            ...imported,
            document: { ...imported.document, html },
          });
          rejected.push("accepted");
        } catch (error) {
          rejected.push(error instanceof Error ? error.message : String(error));
        }
      }
      return {
        document: converted.document,
        reopened,
        losses: converted.losses,
        rejected,
        sourceUntouched:
          converted.sourceUntouched &&
          imported.source.bytes.every((byte, index) => byte === before[index]),
      };
    },
    disposeFirst() {
      first.dispose();
    },
    disposeSecond() {
      second.dispose();
    },
    disposeAll() {
      first?.dispose();
      second?.dispose();
      deck?.dispose();
    },
  },
});
