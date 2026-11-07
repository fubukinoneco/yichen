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
});
