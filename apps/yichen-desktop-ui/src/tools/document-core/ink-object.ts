import { clone, uid, type ElementData } from "./contracts.js";

export interface InkPoint {
  x: number;
  y: number;
  pressure: number;
}
export interface InkStroke {
  id: string;
  color: string;
  width: number;
  points: InkPoint[];
}
export interface InkSlot {
  id: string;
  label: string;
  text: string;
  x: number;
  y: number;
  width: number;
  height: number;
  fontSize: number;
  color: string;
}
export interface InkObject {
  kind: "yichen.ink";
  version: 1;
  objectId: string;
  width: number;
  height: number;
  strokes: InkStroke[];
  slots: InkSlot[];
  background?: {
    kind: "legacy-bitmap";
    dataUrl: string;
    legacyExtension?: unknown;
  };
  fallbackText: string;
}
const record = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === "object" && !Array.isArray(value);
const number = (value: unknown, min: number, max: number): value is number =>
  typeof value === "number" &&
  Number.isFinite(value) &&
  value >= min &&
  value <= max;
const id = (value: unknown): value is string =>
  typeof value === "string" && /^[A-Za-z][A-Za-z0-9_.:-]{0,119}$/.test(value);
const color = (value: unknown): value is string =>
  typeof value === "string" && /^#[\da-f]{6}$/i.test(value);
const embedded = (value: unknown): value is string =>
  typeof value === "string" &&
  value.length <= 15_000_000 &&
  /^data:image\/(?:png|jpe?g|webp);base64,[a-z\d+/=\s]+$/i.test(value);
function fail(message: string): never {
  throw new Error(`手写对象无效：${message}`);
}

export function inkOf(element?: ElementData): InkObject | null {
  const extension = element?.extension as Partial<InkObject> | undefined;
  return extension?.kind === "yichen.ink" && extension.version === 1
    ? (extension as InkObject)
    : null;
}
export function inkText(object: InkObject): string {
  return object.slots.map((slot) => slot.text).join("\n");
}

export function assertInkObject(value: unknown): asserts value is InkObject {
  if (
    !record(value) ||
    value.kind !== "yichen.ink" ||
    value.version !== 1 ||
    !id(value.objectId)
  )
    fail("不支持的类型、版本或标识");
  if (
    !number(value.width, 64, 2048) ||
    !number(value.height, 48, 4096) ||
    value.width * value.height > 8_000_000
  )
    fail("画布尺寸超出范围");
  if (
    !Array.isArray(value.strokes) ||
    value.strokes.length > 2000 ||
    !Array.isArray(value.slots) ||
    value.slots.length > 100
  )
    fail("笔迹或文字槽数量超出范围");
  const ids = new Set<string>();
  let points = 0;
  for (const stroke of value.strokes) {
    if (
      !record(stroke) ||
      !id(stroke.id) ||
      ids.has(stroke.id) ||
      !color(stroke.color) ||
      !number(stroke.width, 0.5, 40) ||
      !Array.isArray(stroke.points) ||
      !stroke.points.length
    )
      fail("笔迹记录无效");
    ids.add(stroke.id);
    points += stroke.points.length;
    if (points > 200_000) fail("笔迹点数量超出范围");
    for (const point of stroke.points)
      if (
        !record(point) ||
        !number(point.x, 0, value.width) ||
        !number(point.y, 0, value.height) ||
        !number(point.pressure, 0, 1)
      )
        fail("笔迹坐标或压感无效");
  }
  for (const slot of value.slots) {
    if (
      !record(slot) ||
      !id(slot.id) ||
      ids.has(slot.id) ||
      typeof slot.label !== "string" ||
      slot.label.length > 200 ||
      typeof slot.text !== "string" ||
      slot.text.length > 20_000
    )
      fail("文字槽记录无效");
    ids.add(slot.id);
    if (
      !number(slot.x, 0, value.width) ||
      !number(slot.y, 0, value.height) ||
      !number(slot.width, 16, value.width) ||
      !number(slot.height, 20, value.height) ||
      slot.x + slot.width > value.width + 0.01 ||
      slot.y + slot.height > value.height + 0.01 ||
      !number(slot.fontSize, 8, 120) ||
      !color(slot.color)
    )
      fail("文字槽坐标或样式无效");
  }
  if (
    value.background !== undefined &&
    (!record(value.background) ||
      value.background.kind !== "legacy-bitmap" ||
      !embedded(value.background.dataUrl))
  )
    fail("旧底图必须是内嵌 PNG、JPEG 或 WebP");
  if (
    typeof value.fallbackText !== "string" ||
    value.fallbackText.length > 2_000_000 ||
    value.fallbackText !== value.slots.map((slot) => slot.text).join("\n")
  )
    fail("文字回退与文字槽不一致");
}

const xml = (text: string) =>
  text.replace(
    /[<>&"']/g,
    (character) =>
      ({
        "<": "&lt;",
        ">": "&gt;",
        "&": "&amp;",
        '"': "&quot;",
        "'": "&apos;",
      })[character]!,
  );
export function inkStrokePath(stroke: InkStroke): string {
  return stroke.points
    .map(
      (point, index) =>
        `${index ? "L" : "M"} ${point.x.toFixed(2)} ${point.y.toFixed(2)}`,
    )
    .join(" ");
}
export function inkSlotLines(slot: InkSlot): string[] {
  const lines: string[] = [];
  let line = "",
    used = 0;
  for (const character of Array.from(slot.text)) {
    if (character === "\n") {
      lines.push(line);
      line = "";
      used = 0;
      continue;
    }
    const advance =
      character.charCodeAt(0) <= 0xff ? slot.fontSize * 0.56 : slot.fontSize;
    if (used + advance > Math.max(slot.fontSize, slot.width - 8)) {
      lines.push(line);
      line = "";
      used = 0;
    }
    line += character;
    used += advance;
  }
  lines.push(line);
  return lines;
}
export function growInkSlot(slot: InkSlot, maxHeight = 4096): InkSlot {
  return {
    ...slot,
    height: Math.max(
      20,
      Math.min(
        maxHeight - slot.y,
        Math.max(
          slot.height,
          inkSlotLines(slot).length * slot.fontSize * 1.5 + 10,
        ),
      ),
    ),
  };
}
export function inkSvg(object: InkObject): string {
  const background = object.background
    ? `<image href="${xml(object.background.dataUrl)}" x="0" y="0" width="${object.width}" height="${object.height}" preserveAspectRatio="none"/>`
    : "";
  const strokes = object.strokes
    .map((stroke) =>
      stroke.points.length === 1
        ? `<circle cx="${stroke.points[0]!.x}" cy="${stroke.points[0]!.y}" r="${stroke.width / 2}" fill="${stroke.color}"/>`
        : `<path d="${inkStrokePath(stroke)}" stroke="${stroke.color}" stroke-width="${stroke.width}" fill="none" stroke-linecap="round" stroke-linejoin="round"/>`,
    )
    .join("");
  const slots = object.slots
    .map(
      (slot) =>
        `<g transform="translate(${slot.x} ${slot.y})"><text x="4" y="${slot.fontSize + 2}" xml:space="preserve" fill="${slot.color}" font-family="Microsoft YaHei, sans-serif" font-size="${slot.fontSize}">${inkSlotLines(
          slot,
        )
          .map(
            (line, index) =>
              `<tspan x="4" dy="${index ? slot.fontSize * 1.5 : 0}">${xml(line)}</tspan>`,
          )
          .join(
            "",
          )}</text><line x1="1" y1="${slot.height - 1}" x2="${slot.width - 1}" y2="${slot.height - 1}" stroke="#6f8d7e" stroke-width="1"/></g>`,
    )
    .join("");
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${object.width}" height="${object.height}" viewBox="0 0 ${object.width} ${object.height}">${background}${strokes}${slots}</svg>`;
}

export function makeInk(options: {
  strokes?: InkStroke[];
  slots?: InkSlot[];
  width: number;
  height: number;
  background?: InkObject["background"];
  id?: string;
  block?: boolean;
  displayWidth?: number;
}): ElementData {
  const extension: InkObject = {
    kind: "yichen.ink",
    version: 1,
    objectId: options.id || uid("ink"),
    width: options.width,
    height: options.height,
    strokes: clone(options.strokes || []),
    slots: clone(options.slots || []),
    fallbackText: "",
  };
  if (options.background) extension.background = clone(options.background);
  extension.fallbackText = inkText(extension);
  assertInkObject(extension);
  const displayWidth = Math.min(
    extension.width,
    Math.max(16, options.displayWidth || extension.width),
  );
  return {
    id: extension.objectId,
    type: "image",
    value: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(inkSvg(extension))}`,
    width: displayWidth,
    height: (extension.height * displayWidth) / extension.width,
    imgDisplay: options.block === false ? "inline" : "block",
    hint: extension.fallbackText || "手写图",
    extension,
  };
}
