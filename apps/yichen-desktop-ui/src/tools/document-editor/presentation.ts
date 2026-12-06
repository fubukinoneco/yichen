export type DocumentEditorPresentation = 'read' | 'quick' | 'full';

export function assertDocumentEditorPresentation(value: string): asserts value is DocumentEditorPresentation {
  if (value !== 'read' && value !== 'quick' && value !== 'full') {
    throw new Error('text_editor.invalid_presentation');
  }
}
