import { clone, type ElementData, type FlowData } from "./contracts.js";
import { controlElements, walkElements } from "./objects.js";

export type AnnotationAnchorState = "located" | "missing" | "ambiguous";

const textTypes = new Set([undefined, "text", "superscript", "subscript"]);
const textWrappers = new Set(["title", "list", "area", "hyperlink", "date"]);

function hasAnchor(element: ElementData, id: string): boolean {
  return Array.isArray(element.groupIds) && element.groupIds.includes(id);
}

export function isHiddenDocumentElement(element: ElementData): boolean {
  const area = element.area as { hide?: boolean } | undefined;
  const control = element.control as { hide?: boolean } | undefined;
  const trace = Array.isArray(element.trace)
    ? (element.trace as { type?: string }[])
    : undefined;
  return !!(
    element.hide ||
    area?.hide ||
    control?.hide ||
    trace?.at(-1)?.type === "deleted"
  );
}

// Serialized text wrappers flatten into one engine stream; cells and controls do
// not. Private semantic children are retained data, never visible anchor sites.
export function anchorState(flow: FlowData, id: string): AnnotationAnchorState {
  if (!id) return "missing";
  let segments = 0;
  let unsupported = false;
  let hiddenBinding = false;
  const scan = (
    elements: ElementData[],
    supported: boolean,
    stream = { anchored: false },
  ) => {
    for (const element of elements) {
      if (isHiddenDocumentElement(element)) {
        walkElements([element], (child) => {
          if (hasAnchor(child, id)) hiddenBinding = true;
        });
        stream.anchored = false;
        continue;
      }
      const own = hasAnchor(element, id);
      const control = controlElements(element);
      if (control !== undefined) {
        if (own) unsupported = true;
        stream.anchored = false;
        scan(control, false);
      } else if (Array.isArray(element.trList)) {
        if (own) unsupported = true;
        stream.anchored = false;
        for (const row of element.trList as {
          tdList: { value: ElementData[] }[];
        }[]) {
          for (const cell of row.tdList) scan(cell.value, supported);
        }
      } else if (
        Array.isArray(element.valueList) &&
        textWrappers.has(element.type || "")
      ) {
        if (own) unsupported = true;
        scan(element.valueList as ElementData[], supported, stream);
      } else if (textTypes.has(element.type) && element.value.length) {
        if (own) {
          if (!stream.anchored) segments++;
          if (!supported) unsupported = true;
        }
        stream.anchored = own;
      } else {
        if (own) unsupported = true;
        stream.anchored = false;
      }
    }
  };
  scan(flow.header, false);
  scan(flow.main, true);
  scan(flow.footer, false);
  // The native locator chooses the first group, including hidden members.
  if (unsupported || segments > 1 || (hiddenBinding && segments > 0))
    return "ambiguous";
  return segments ? "located" : "missing";
}

export function withoutAnnotationAnchors(
  flow: FlowData,
  ids: string[],
): FlowData {
  const result = clone(flow);
  const removed = new Set(ids);
  if (!removed.size) return result;
  for (const elements of [result.header, result.main, result.footer]) {
    walkElements(
      elements,
      (element) => {
        if (!Array.isArray(element.groupIds)) return;
        const kept = element.groupIds.filter((id) => !removed.has(id));
        if (kept.length) element.groupIds = kept;
        else delete element.groupIds;
      },
      { includeSemanticChildren: true },
    );
  }
  return result;
}

// canvas-editor normalizes runs with shallow object spreads. Giving every
// grouped grapheme its own array prevents overlap edits mutating adjacent text.
export function independentAnchorRuns(flow: FlowData): FlowData {
  const result = clone(flow);
  const segmenter = new Intl.Segmenter();
  const split = (elements: ElementData[]): ElementData[] =>
    elements.flatMap((element) => {
      if (Array.isArray(element.valueList))
        element.valueList = split(element.valueList as ElementData[]);
      const control = element.control as { value?: ElementData[] } | undefined;
      if (Array.isArray(control?.value)) control.value = split(control.value);
      if (Array.isArray(element.trList)) {
        for (const row of element.trList as {
          tdList: { value: ElementData[] }[];
        }[]) {
          for (const cell of row.tdList) cell.value = split(cell.value);
        }
      }
      if (Array.isArray(element.groupIds)) {
        const groups = [...new Set(element.groupIds)];
        if (textTypes.has(element.type) && element.value.length > 1) {
          return [...segmenter.segment(element.value)].map(({ segment }) => ({
            ...element,
            value: segment,
            groupIds: [...groups],
          }));
        }
        element.groupIds = groups;
      }
      return [element];
    });
  result.header = split(result.header);
  result.main = split(result.main);
  result.footer = split(result.footer);
  return result;
}
