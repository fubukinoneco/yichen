import {
  clone,
  uid,
  type CanvasData,
  type DocumentSurface,
  type ElementData,
  type FlowData,
  type NotebookDocument,
  type LeafDocument,
  type LeafReferenceLocation,
  type SurfaceKind,
} from "./contracts.js";
import {
  anchorState,
  isHiddenDocumentElement,
  withoutAnnotationAnchors,
  type AnnotationAnchorState,
} from "./annotation-anchors.js";
import {
  newLeaf,
  SnapshotValidationError,
  validateDocument,
} from "./document-model.js";
import {
  controlElements,
  leafOf,
  leafIdFromUrl,
  semanticOf,
} from "./objects.js";

export function surfaceOf(
  document: NotebookDocument,
  flowId = "main",
): DocumentSurface | undefined {
  return flowId === "main"
    ? document
    : document.leaves.find((leaf) => leaf.id === flowId);
}

export function canvasOf(
  document: NotebookDocument,
  flowId = "main",
): CanvasData | undefined {
  const surface = surfaceOf(document, flowId);
  return surface?.kind === "canvas" ? surface.canvas : undefined;
}

// An explicit empty list means unreferenced, not a request to restore a legacy link.
export function leafReferences(leaf: LeafDocument): LeafReferenceLocation[] {
  return (
    leaf.references ?? [
      {
        id: `legacy_${leaf.id}`,
        sourceFlowId: leaf.parentFlowId,
        anchor: leaf.anchor ?? {
          kind: "marker",
          elementId: leaf.anchorElementId,
        },
      },
    ]
  );
}

function visitRendered(
  elements: ElementData[],
  visit: (element: ElementData, hidden: boolean) => void | boolean,
  parentHidden = false,
): void {
  for (const element of elements) {
    const hidden = parentHidden || isHiddenDocumentElement(element);
    if (visit(element, hidden) === false) continue;
    if (Array.isArray(element.valueList))
      visitRendered(element.valueList as ElementData[], visit, hidden);
    const control = controlElements(element);
    if (control) visitRendered(control, visit, hidden);
    if (Array.isArray(element.trList))
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[]) {
        for (const cell of row.tdList) visitRendered(cell.value, visit, hidden);
      }
  }
}

export function leafAnchorState(
  document: NotebookDocument,
  leaf: LeafDocument,
  reference = leafReferences(leaf)[0],
): AnnotationAnchorState {
  if (!reference) return "missing";
  const surface = surfaceOf(document, reference.sourceFlowId);
  if (!surface) return "missing";
  const anchor = reference.anchor;
  const flows: FlowData[] = [];
  if (surface.kind === "canvas") {
    const nodes = (surface.canvas?.nodes || []).filter(
      (node) => !anchor.nodeId || node.id === anchor.nodeId,
    );
    if (anchor.nodeId && nodes.length > 1) return "ambiguous";
    if (anchor.kind === "object") {
      const containers = nodes.filter((node) => node.id === anchor.elementId);
      if (containers.length)
        return containers.length === 1 ? "located" : "ambiguous";
    }
    for (const node of nodes)
      flows.push({ header: [], main: [node.content], footer: [] });
  } else {
    if (anchor.nodeId) return "missing";
    flows.push(surface.content);
  }
  if (anchor.kind === "text") {
    const states = flows.map((flow) => anchorState(flow, anchor.id));
    if (
      states.includes("ambiguous") ||
      states.filter((state) => state === "located").length > 1
    )
      return "ambiguous";
    return states.includes("located") ? "located" : "missing";
  }
  const matches: { element: ElementData; hidden: boolean }[] = [];
  for (const flow of flows)
    for (const elements of [flow.header, flow.main, flow.footer]) {
      visitRendered(elements, (element, hidden) => {
        if (element.id === anchor.elementId) {
          matches.push({ element, hidden });
          // The engine repeats a hyperlink wrapper's identity on its label glyphs.
          if (
            anchor.kind === "marker" &&
            leafOf(element)?.anchorId === anchor.elementId
          )
            return false;
        }
      });
    }
  if (matches.length > 1) return "ambiguous";
  if (!matches.length || matches[0]!.hidden) return "missing";
  if (anchor.kind === "marker") {
    const marker = leafOf(matches[0]!.element) as {
      leafId: string;
      anchorId: string;
      referenceId?: string;
    } | null;
    if (
      !marker ||
      marker.leafId !== leaf.id ||
      marker.anchorId !== anchor.elementId ||
      (marker.referenceId && marker.referenceId !== reference.id)
    )
      return "missing";
  }
  return "located";
}

export function collectDocumentAnnotationIds(
  document: NotebookDocument,
): string[] {
  return [
    ...new Set([
      ...(document.notes || []).flatMap((note) =>
        note.anchor ? [note.anchor.id] : [],
      ),
      ...document.leaves.flatMap((leaf) =>
        leafReferences(leaf).flatMap((reference) =>
          reference.anchor.kind === "text" ? [reference.anchor.id] : [],
        ),
      ),
    ]),
  ];
}

function syncFirstReference(leaf: LeafDocument): void {
  const first = leaf.references?.[0];
  if (!first) return;
  leaf.parentFlowId = first.sourceFlowId;
  leaf.anchorElementId =
    first.anchor.kind === "text" ? first.anchor.id : first.anchor.elementId;
  leaf.anchor = clone(first.anchor);
}

function targetLeaf(document: NotebookDocument, leafId: string): LeafDocument {
  const leaf = document.leaves.find((candidate) => candidate.id === leafId);
  if (!leaf) throw new SnapshotValidationError("Leaf book does not exist.");
  return leaf;
}

// Content insertion/removal belongs to the caller's same editor transaction.
export function addLeafReference(
  document: NotebookDocument,
  leafId: string,
  reference: LeafReferenceLocation,
): NotebookDocument {
  const result = clone(document),
    leaf = targetLeaf(result, leafId);
  leaf.references = [...leafReferences(leaf), clone(reference)];
  syncFirstReference(leaf);
  return validateDocument(result);
}

export function removeLeafReference(
  document: NotebookDocument,
  leafId: string,
  referenceId: string,
): NotebookDocument {
  const result = clone(document),
    leaf = targetLeaf(result, leafId),
    references = leafReferences(leaf);
  if (!references.some((reference) => reference.id === referenceId))
    throw new SnapshotValidationError(
      "Leaf reference location does not exist.",
    );
  leaf.references = references.filter(
    (reference) => reference.id !== referenceId,
  );
  syncFirstReference(leaf);
  return validateDocument(result);
}

export function legacyAnnotationToLeaf(
  document: NotebookDocument,
  noteId: string,
  kind: SurfaceKind = "paged",
): NotebookDocument {
  const result = clone(document),
    note = result.notes?.find((candidate) => candidate.id === noteId);
  if (!note || note.kind !== "annotation" || !note.anchor)
    throw new SnapshotValidationError("A legacy text annotation is required.");
  const source = surfaceOf(result, note.flowId);
  if (!source)
    throw new SnapshotValidationError("Annotation source flow does not exist.");
  const anchor = {
    kind: "text" as const,
    id: note.anchor.id,
    quote: note.anchor.quote,
  };
  const leaf = newLeaf("Annotation", note.flowId, note.anchor.id, source.page, {
    kind,
    anchor,
    references: [
      {
        id: uid("reference"),
        sourceFlowId: note.flowId,
        anchor,
        createdAt: note.createdAt,
      },
    ],
  });
  leaf.createdAt = note.createdAt;
  leaf.updatedAt = note.updatedAt;
  if (note.resolved !== undefined) leaf.resolved = note.resolved;
  if (kind === "canvas")
    leaf.canvas!.nodes.push({
      id: uid("canvas"),
      x: 80,
      y: 80,
      width: 400,
      height: 240,
      content: { value: note.text },
    });
  else leaf.content.main = [{ value: note.text }];
  result.leaves.push(leaf);
  result.notes = result.notes!.filter((candidate) => candidate.id !== noteId);
  return validateDocument(result);
}

function removeBookMarkers(
  elements: ElementData[],
  leafId: string,
  preserveSlots = false,
): ElementData[] {
  return elements.flatMap((element) => {
    if (
      leafOf(element)?.leafId === leafId ||
      (!element.extension && leafIdFromUrl(element.url) === leafId)
    ) {
      if (!preserveSlots) return [];
      // Semantic source indices own array positions. Keep their text, not a dead link.
      delete element.extension;
      delete element.url;
      if (element.type === "hyperlink") element.type = "text";
    }
    if (Array.isArray(element.valueList))
      element.valueList = removeBookMarkers(
        element.valueList as ElementData[],
        leafId,
        preserveSlots,
      );
    const control = element.control as { value?: ElementData[] } | undefined;
    if (Array.isArray(control?.value))
      control.value = removeBookMarkers(control.value, leafId, preserveSlots);
    if (Array.isArray(element.trList))
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[]) {
        for (const cell of row.tdList)
          cell.value = removeBookMarkers(cell.value, leafId, preserveSlots);
      }
    const semantic = semanticOf(element);
    if (semantic)
      semantic.children = removeBookMarkers(semantic.children, leafId, true);
    return [element];
  });
}

export function deleteLeafBook(
  document: NotebookDocument,
  leafId: string,
): NotebookDocument {
  const result = clone(document);
  targetLeaf(result, leafId);
  const beforeIds = collectDocumentAnnotationIds(result);
  result.leaves = result.leaves.filter((leaf) => leaf.id !== leafId);
  if (result.notes)
    result.notes = result.notes.filter((note) => note.flowId !== leafId);
  if (!document.notes) delete result.notes;
  for (const leaf of result.leaves) {
    leaf.references = leafReferences(leaf).filter(
      (reference) => reference.sourceFlowId !== leafId,
    );
    syncFirstReference(leaf);
  }
  const used = new Set(collectDocumentAnnotationIds(result)),
    abandoned = beforeIds.filter((id) => !used.has(id));
  const clean = (flow: FlowData): FlowData => {
    const stripped = withoutAnnotationAnchors(flow, abandoned);
    for (const zone of ["header", "main", "footer"] as const)
      stripped[zone] = removeBookMarkers(stripped[zone], leafId);
    return stripped;
  };
  for (const surface of [result, ...result.leaves]) {
    surface.content = clean(surface.content);
    if (surface.canvas)
      surface.canvas.nodes = surface.canvas.nodes.flatMap((node) => {
        if (
          leafOf(node.content)?.leafId === leafId ||
          (!node.content.extension &&
            leafIdFromUrl(node.content.url) === leafId)
        )
          return [];
        node.content = clean({ header: [], main: [node.content], footer: [] })
          .main[0]!;
        return [node];
      });
  }
  return validateDocument(result);
}
