import {
  clone,
  type DocumentSurface,
  type NotebookDocument,
  type LeafDocument,
} from "./contracts.js";
import { leafReferences, surfaceOf } from "./leaf-annotations.js";
import { elementText } from "./objects.js";

// This is a local read projection, not a policy for expanding loose-leaf links.
export function naturalLanguageProjection(doc: NotebookDocument) {
  const surfaces = [doc, ...doc.leaves].map((surface) => {
    const { content, canvas, ...rest } = surface;
    const attributes = clone(rest) as Record<string, unknown>;
    delete attributes.leaves;
    delete attributes.notes;
    return {
      ...attributes,
      id: surface === doc ? "main" : surface.id,
      title: surface.title,
      kind: surface.kind || "paged",
      ...(surface === doc
        ? {}
        : { references: clone(leafReferences(surface as LeafDocument)) }),
      ...(surface.kind === "canvas"
        ? {
            canvas: {
              ...clone(canvas!),
              nodes: (canvas?.nodes || []).map((node) => {
                const { content: nodeContent, ...nodeAttributes } = node;
                return {
                  ...clone(nodeAttributes),
                  text: elementText([nodeContent]),
                };
              }),
            },
          }
        : {
            header: elementText(content.header),
            body: elementText(content.main),
            footer: elementText(content.footer),
          }),
    };
  });
  return {
    documentId: doc.id,
    revision: doc.revision,
    kind: doc.kind || "paged",
    surfaces,
    ...(doc.kind === "canvas"
      ? {
          nodes: (doc.canvas?.nodes || []).map((node) => ({
            id: node.id,
            text: elementText([node.content]),
          })),
        }
      : {
          flows: [
            { id: "main", title: doc.title, content: doc.content },
            ...doc.leaves.filter((leaf) => leaf.kind !== "canvas"),
          ].map((flow) => ({
            id: flow.id,
            title: flow.title,
            header: elementText(flow.content.header),
            body: elementText(flow.content.main),
            footer: elementText(flow.content.footer),
          })),
        }),
    ...(doc.notes ? { legacyNotes: clone(doc.notes) } : {}),
    notePolicy:
      "Surfaces are independent; notes and references are never recursively expanded or appended.",
  };
}

export function projectionText(doc: NotebookDocument, flowId = "main"): string {
  const surface: DocumentSurface | undefined = surfaceOf(doc, flowId);
  if (!surface) throw new Error("Projection surface does not exist.");
  if (surface.kind === "canvas")
    return (surface.canvas?.nodes || [])
      .map((node) => elementText([node.content]))
      .join("\n");
  return elementText(surface.content.main);
}
