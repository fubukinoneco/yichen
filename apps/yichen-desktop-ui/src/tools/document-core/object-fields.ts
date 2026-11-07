import { clone, type ElementData } from "./contracts.js";
import { diagramImage, semanticOf } from "./objects.js";
import {
  assertSemanticConstruction,
  applySemanticLayout,
  compileSemanticConstruction,
  fitConstruction,
  semanticEditableRegions,
  type ObjectFieldPathPart,
} from "./semantic-construction.js";
import {
  assertInkObject,
  growInkSlot,
  inkOf,
  inkSlotLines,
  inkText,
  makeInk,
} from "./ink-object.js";

export interface EditableObjectField {
  id: string;
  label: string;
  text: string;
  x: number;
  y: number;
  width: number;
  height: number;
}
interface LocatedField extends EditableObjectField {
  path: ObjectFieldPathPart[];
  z: number;
}
const fieldId = (path: ObjectFieldPathPart[]) =>
  `field:${encodeURIComponent(JSON.stringify(path))}`;
function fields(element: ElementData): LocatedField[] {
  const semantic = semanticOf(element),
    ink = inkOf(element);
  if (semantic?.construction?.version === 1) {
    assertSemanticConstruction(semantic.construction, semantic.children);
    const sx =
        (Number(element.width) || semantic.construction.width) /
        semantic.construction.width,
      sy =
        (Number(element.height) || semantic.construction.height) /
        semantic.construction.height;
    return semanticEditableRegions(
      semantic.construction,
      semantic.children,
    ).map((region) => {
      const path: ObjectFieldPathPart[] = ["extension", ...region.path];
      return {
        id: fieldId(path),
        label: region.label,
        text: region.text,
        x: region.x * sx,
        y: region.y * sy,
        width: region.width * sx,
        height: region.height * sy,
        path,
        z: region.z,
      };
    });
  }
  if (ink) {
    assertInkObject(ink);
    const sx = (Number(element.width) || ink.width) / ink.width,
      sy = (Number(element.height) || ink.height) / ink.height;
    return ink.slots.map((slot, index) => {
      const path: ObjectFieldPathPart[] = [
        "extension",
        "slots",
        { slotId: slot.id },
        "text",
      ];
      return {
        id: fieldId(path),
        label: slot.label,
        text: slot.text,
        x: slot.x * sx,
        y: slot.y * sy,
        width: slot.width * sx,
        height: slot.height * sy,
        path,
        z: index,
      };
    });
  }
  return [];
}
export function editableObjectFields(
  element: ElementData,
): EditableObjectField[] {
  return fields(element).map(({ path: _, z: __, ...field }) => field);
}

export function nearestObjectField(
  element: ElementData,
  point: { x: number; y: number },
): EditableObjectField | null {
  if (!Number.isFinite(point.x) || !Number.isFinite(point.y)) return null;
  const ranked = fields(element)
    .map((field) => {
      const dx = Math.max(
          field.x - point.x,
          0,
          point.x - field.x - field.width,
        ),
        dy = Math.max(field.y - point.y, 0, point.y - field.y - field.height);
      return {
        field,
        distance: dx * dx + dy * dy,
        center:
          (point.x - field.x - field.width / 2) ** 2 +
          (point.y - field.y - field.height / 2) ** 2,
      };
    })
    .sort(
      (a, b) =>
        a.distance - b.distance ||
        a.center - b.center ||
        b.field.z - a.field.z ||
        a.field.id.localeCompare(b.field.id),
    );
  const result = ranked[0]?.field;
  if (!result) return null;
  const { path: _, z: __, ...field } = result;
  return field;
}

function pathTarget(
  root: unknown,
  path: ObjectFieldPathPart[],
): { parent: Record<string | number, unknown>; key: string | number } {
  let current: unknown = root;
  for (let index = 0; index < path.length - 1; index++) {
    const part = path[index]!;
    if (typeof part === "object") {
      if (!Array.isArray(current))
        throw new Error("输入框位置已改变，请重新选择。");
      const id = "nodeId" in part ? part.nodeId : part.slotId;
      current = current.find(
        (item) => item && typeof item === "object" && item.id === id,
      );
    } else
      current = (current as Record<string | number, unknown> | undefined)?.[
        part
      ];
    if (!current || typeof current !== "object")
      throw new Error("输入框位置已改变，请重新选择。");
  }
  const key = path.at(-1);
  if (typeof key === "object" || key === undefined)
    throw new Error("输入框引用无效。");
  return { parent: current as Record<string | number, unknown>, key };
}

function refreshKnown(element: ElementData, depth = 0): ElementData {
  if (depth > 32) throw new Error("对象嵌套超过 32 层，未修改。");
  const semantic = semanticOf(element),
    ink = inkOf(element);
  if (semantic) {
    if (
      semantic.construction &&
      (semantic.construction as { version: unknown }).version !== 1
    )
      return element;
    semantic.children = semantic.children.map((child) =>
      refreshKnown(child, depth + 1),
    );
    if (semantic.construction) {
      for (const node of semantic.construction.nodes) {
        if (node.kind !== "source" || node.sourceIndices?.length !== 1)
          continue;
        const child = semantic.children[node.sourceIndices[0]!]!;
        if (
          (semanticOf(child) || inkOf(child)) &&
          Number(child.width) > 0 &&
          Number(child.height) > 0
        )
          node.height = Math.max(
            node.height,
            Math.min(
              8192 - node.y - 12,
              (node.width * Number(child.height)) / Number(child.width),
            ),
          );
      }
      semantic.construction =
        semantic.construction.assist && semantic.construction.assist !== "free"
          ? applySemanticLayout(
              semantic.construction,
              semantic.construction.assist,
              semantic.children,
            )
          : fitConstruction(semantic.construction, semantic.children);
      const compiled = compileSemanticConstruction(
        semantic.construction,
        semantic.children,
      );
      if (compiled.diagnostics.length)
        throw new Error(
          compiled.diagnostics.map((issue) => issue.message).join("\n"),
        );
      semantic.output = compiled.output;
      semantic.fallbackText = compiled.output;
      element.hint = compiled.output;
    }
    const image = diagramImage(semantic, Number(element.width) || 320);
    element.value = image.url;
    element.width = image.width;
    element.height = image.height;
  } else if (ink) {
    const maxHeight = Math.min(4096, Math.floor(8_000_000 / ink.width));
    ink.slots = ink.slots.map((slot) => {
      const needed = inkSlotLines(slot).length * slot.fontSize * 1.5 + 10;
      if (slot.y + needed > maxHeight)
        throw new Error("文字超出手写图的可保存高度，请缩短内容或拆分文字槽。");
      return growInkSlot(slot, maxHeight);
    });
    ink.height = Math.max(
      ink.height,
      ...ink.slots.map((slot) => slot.y + slot.height),
    );
    ink.fallbackText = inkText(ink);
    const next = makeInk({
      ...ink,
      id: ink.objectId,
      displayWidth: Number(element.width) || ink.width,
      block: element.imgDisplay !== "inline",
    });
    return {
      ...element,
      ...next,
      extension: { ...ink, ...(next.extension as object) },
    };
  }
  if (Array.isArray(element.valueList))
    element.valueList = (element.valueList as ElementData[]).map((child) =>
      refreshKnown(child, depth + 1),
    );
  const control = element.control as { value?: ElementData[] } | undefined;
  if (Array.isArray(control?.value))
    control.value = control.value.map((child) =>
      refreshKnown(child, depth + 1),
    );
  if (Array.isArray(element.trList))
    for (const row of element.trList as {
      tdList: { value: ElementData[] }[];
    }[])
      for (const cell of row.tdList)
        cell.value = cell.value.map((child) => refreshKnown(child, depth + 1));
  return element;
}

export function updateObjectField(
  element: ElementData,
  id: string,
  text: string,
): ElementData {
  if (typeof text !== "string" || text.length > 20_000)
    throw new Error("输入内容过长，单个输入框最多 20,000 字符。");
  const field = fields(element).find((item) => item.id === id);
  if (!field)
    throw new Error("当前对象没有这个可编辑输入框，未知版本不会被改写。");
  const next = clone(element),
    target = pathTarget(next, field.path);
  target.parent[target.key] = text;
  return refreshKnown(next);
}
