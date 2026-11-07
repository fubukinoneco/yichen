import { clone, type ElementData } from "./contracts.js";

export function isCanvasText(element: ElementData): boolean {
  return (
    !element.extension &&
    [undefined, "text", "area"].includes(element.type) &&
    !element.control &&
    !element.trList &&
    (!element.valueList ||
      (Array.isArray(element.valueList) &&
        (element.valueList as ElementData[]).every(isCanvasText)))
  );
}

function characters(element: ElementData): ElementData[] {
  if (!isCanvasText(element))
    throw new Error("此对象不是可绑定文字的画布文本框。");
  if (Array.isArray(element.valueList))
    return (element.valueList as ElementData[]).flatMap(characters);
  return Array.from(element.value).map((value) => {
    const item = { ...clone(element), value };
    delete item.id;
    return item;
  });
}

export function canvasText(element: ElementData): string {
  return characters(element)
    .map((item) => item.value)
    .join("");
}

function withCharacters(
  element: ElementData,
  items: ElementData[],
): ElementData {
  const result = clone(element);
  delete result.groupIds;
  result.type = "area";
  result.value = "";
  result.valueList = items;
  return result;
}

export interface CanvasTextEdit {
  start: number;
  end: number;
  inputType: string;
  before: string;
}

// Retained characters are determined by an input range, never by matching repeated text.
export function changeCanvasText(
  element: ElementData,
  value: string,
  edit?: CanvasTextEdit,
): ElementData {
  const old = characters(element),
    before = old.map((item) => item.value).join("");
  let start = edit?.start ?? 0,
    end = edit?.end ?? before.length;
  if (edit && start === end && edit.inputType.startsWith("delete")) {
    const removed = Math.max(0, before.length - value.length);
    if (edit.inputType.endsWith("Backward")) start -= removed;
    else end += removed;
  }
  const tail = before.slice(end),
    insertedLength = value.length - start - tail.length;
  const reliable =
    !!edit &&
    edit.before === before &&
    Number.isInteger(start) &&
    Number.isInteger(end) &&
    start >= 0 &&
    end >= start &&
    end <= before.length &&
    insertedLength >= 0 &&
    value.slice(0, start) === before.slice(0, start) &&
    value.slice(start + insertedLength) === tail;
  if (!reliable) {
    const style = clone(old[0] || { value: "" });
    delete style.groupIds;
    delete style.id;
    return withCharacters(
      element,
      Array.from(value).map((text) => ({ ...clone(style), value: text })),
    );
  }
  const prefix = Array.from(before.slice(0, start)).length,
    suffix = Array.from(tail).length;
  const left = old[prefix - 1],
    right = old[old.length - suffix];
  const leftIds = Array.isArray(left?.groupIds) ? left.groupIds : [];
  const rightIds = Array.isArray(right?.groupIds) ? right.groupIds : [];
  const shared = leftIds.filter((id) => rightIds.includes(id));
  const style = clone(left || right || { value: "" });
  delete style.groupIds;
  delete style.id;
  const inserted = Array.from(value.slice(start, start + insertedLength)).map(
    (text) => ({
      ...clone(style),
      value: text,
      ...(shared.length ? { groupIds: [...shared] } : {}),
    }),
  );
  return withCharacters(element, [
    ...old.slice(0, prefix),
    ...inserted,
    ...(suffix ? old.slice(-suffix) : []),
  ]);
}

export function bindCanvasText(
  element: ElementData,
  start: number,
  end: number,
  id: string,
): ElementData {
  const items = characters(element),
    text = items.map((item) => item.value).join("");
  if (
    !Number.isInteger(start) ||
    !Number.isInteger(end) ||
    start < 0 ||
    end <= start ||
    end > text.length ||
    end - start > 4000
  )
    throw new Error("画布文字选区已失效，请重新选择。");
  let offset = 0;
  for (const item of items) {
    const next = offset + item.value.length;
    if (offset < end && next > start)
      item.groupIds = [
        ...new Set([
          ...(Array.isArray(item.groupIds) ? item.groupIds : []),
          id,
        ]),
      ];
    offset = next;
  }
  return withCharacters(element, items);
}

export function canvasAnchorRange(
  element: ElementData,
  id: string,
): { start: number; end: number } | null {
  if (!isCanvasText(element)) return null;
  let offset = 0,
    start = -1,
    end = -1,
    closed = false;
  for (const item of characters(element)) {
    const next = offset + item.value.length;
    if (Array.isArray(item.groupIds) && item.groupIds.includes(id)) {
      if (closed) return null;
      if (start < 0) start = offset;
      end = next;
    } else if (start >= 0) closed = true;
    offset = next;
  }
  return start >= 0 ? { start, end } : null;
}
