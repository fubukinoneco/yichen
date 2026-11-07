import type { OfficeDocumentByKind, OfficeDocumentKind } from "./models.js";

export type OfficeEditorPresentation = "read" | "quick" | "full";

export type OfficeEditorState = Readonly<{
  generation: number;
  dirty: boolean;
  readOnly: boolean;
  composing: boolean;
  canUndo: boolean;
  canRedo: boolean;
  disposed: boolean;
}>;

export type OfficeEditorSnapshot<K extends OfficeDocumentKind> = Readonly<{
  generation: number;
  document: OfficeDocumentByKind[K];
}>;

/** The engine is the only undo authority; the owner persists settled snapshots. */
export interface OfficeEditorHandle<K extends OfficeDocumentKind> {
  readonly kind: K;
  mount(container: HTMLElement): void;
  unmount(): void;
  read(): OfficeDocumentByKind[K];
  rename(title: string): void;
  flush(): Promise<OfficeEditorSnapshot<K>>;
  getState(): OfficeEditorState;
  subscribe(listener: (state: OfficeEditorState) => void): () => void;
  setReadOnly(readOnly: boolean): void;
  setPresentation(presentation: OfficeEditorPresentation): void;
  undo(): Promise<void> | void;
  redo(): Promise<void> | void;
  acknowledgeSaved(generation: number): void;
  dispose(): void;
}

export type OfficeEditorOptions<K extends OfficeDocumentKind> = Readonly<{
  document: OfficeDocumentByKind[K];
  readOnly?: boolean;
  presentation?: OfficeEditorPresentation;
  initialGeneration?: number;
  initialDirty?: boolean;
}>;

export type OfficeEditorFactory<K extends OfficeDocumentKind> = (
  options: OfficeEditorOptions<K>,
) => Promise<OfficeEditorHandle<K>>;

export type WorkbookEditorHandle = OfficeEditorHandle<"workbook">;
export type DeckEditorHandle = OfficeEditorHandle<"deck">;
