import { type ElementData, type NotebookDocument } from "./contracts.js";
import {
  collectDocumentAnnotationIds,
  leafAnchorState,
  leafReferences,
  removeLeafReference,
  surfaceOf,
} from "./leaf-annotations.js";
import { withoutAnnotationAnchors } from "./annotation-anchors.js";
import { leafOf } from "./objects.js";

function removeMarker(
  elements: ElementData[],
  id: string,
  leafId: string,
  referenceId: string,
): ElementData[] {
  return elements.flatMap((element) => {
    const marker = leafOf(element);
    if (
      element.id === id &&
      marker?.leafId === leafId &&
      (!marker.referenceId || marker.referenceId === referenceId)
    )
      return [];
    if (Array.isArray(element.valueList))
      element.valueList = removeMarker(
        element.valueList as ElementData[],
        id,
        leafId,
        referenceId,
      );
    const control = element.control as { value?: ElementData[] } | undefined;
    if (Array.isArray(control?.value))
      control.value = removeMarker(control.value, id, leafId, referenceId);
    if (Array.isArray(element.trList))
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[])
        for (const cell of row.tdList)
          cell.value = removeMarker(cell.value, id, leafId, referenceId);
    return [element];
  });
}

export function unlinkLeafLocation(
  document: NotebookDocument,
  leafId: string,
  referenceId: string,
): NotebookDocument {
  const leaf = document.leaves.find((item) => item.id === leafId);
  const ref =
    leaf && leafReferences(leaf).find((item) => item.id === referenceId);
  if (!ref) throw new Error("引用位置已经改变，请重新打开引用列表。");
  const result = removeLeafReference(document, leafId, referenceId),
    source = surfaceOf(result, ref.sourceFlowId);
  if (
    source &&
    ref.anchor.kind === "marker" &&
    leafAnchorState(document, leaf!, ref) === "located"
  ) {
    const id = ref.anchor.elementId;
    for (const zone of ["header", "main", "footer"] as const)
      source.content[zone] = removeMarker(
        source.content[zone],
        id,
        leafId,
        referenceId,
      );
    if (source.canvas)
      source.canvas.nodes = source.canvas.nodes.flatMap((node) => {
        if (ref.anchor.nodeId && node.id !== ref.anchor.nodeId) return [node];
        const content = removeMarker([node.content], id, leafId, referenceId);
        return content.length ? [{ ...node, content: content[0]! }] : [];
      });
  }
  if (
    ref.anchor.kind === "text" &&
    !collectDocumentAnnotationIds(result).includes(ref.anchor.id)
  ) {
    for (const surface of [result, ...result.leaves]) {
      surface.content = withoutAnnotationAnchors(surface.content, [
        ref.anchor.id,
      ]);
      if (surface.canvas)
        surface.canvas.nodes = surface.canvas.nodes.map((node) => ({
          ...node,
          content: withoutAnnotationAnchors(
            { header: [], main: [node.content], footer: [] },
            [ref.anchor.kind === "text" ? ref.anchor.id : ""],
          ).main[0]!,
        }));
    }
  }
  return result;
}
