import {
  clone,
  type DocumentNote,
  type NotebookDocument,
} from "./contracts.js";
import { SnapshotValidationError, validateDocument } from "./document-model.js";
import { withoutAnnotationAnchors } from "./annotation-anchors.js";
import { collectDocumentAnnotationIds } from "./leaf-annotations.js";

export function documentNotes(
  document: NotebookDocument,
  flowId?: string,
): DocumentNote[] {
  return clone(
    (document.notes || []).filter(
      (note) => flowId === undefined || note.flowId === flowId,
    ),
  );
}

// A caller binds a new annotation's real character range in this same draft transaction.
export function putDocumentNote(
  document: NotebookDocument,
  note: DocumentNote,
): NotebookDocument {
  const result = clone(document),
    notes = result.notes || [];
  const index = notes.findIndex((existing) => existing.id === note.id);
  if (index < 0) notes.push(clone(note));
  else notes[index] = clone(note);
  result.notes = notes;
  return validateDocument(result);
}

export function deleteDocumentNote(
  document: NotebookDocument,
  noteId: string,
): NotebookDocument {
  const result = clone(document),
    note = result.notes?.find((candidate) => candidate.id === noteId);
  if (!note) throw new SnapshotValidationError("Document note does not exist.");
  result.notes = result.notes!.filter((candidate) => candidate.id !== noteId);
  const anchorId = note.anchor?.id;
  if (anchorId && !collectDocumentAnnotationIds(result).includes(anchorId)) {
    for (const surface of [result, ...result.leaves]) {
      surface.content = withoutAnnotationAnchors(surface.content, [anchorId]);
      for (const node of surface.canvas?.nodes || []) {
        node.content = withoutAnnotationAnchors(
          { header: [], main: [node.content], footer: [] },
          [anchorId],
        ).main[0]!;
      }
    }
  }
  return validateDocument(result);
}
