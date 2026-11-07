export const TEXT_EDITOR_STYLE_METADATA_KEY = "yichen_text_styles";
export const TEXT_EDITOR_STYLE_SCHEMA_VERSION = 1;
export const TEXT_EDITOR_CUSTOM_STYLE_LIMIT = 24;

export const textEditorFontFamilies = [
  { value: "", label: "默认字体" },
  {
    value: '"Microsoft YaHei UI", "Segoe UI", sans-serif',
    label: "微软雅黑",
  },
  { value: 'SimSun, "Songti SC", serif', label: "宋体" },
  {
    value: 'SimHei, "Microsoft YaHei UI", sans-serif',
    label: "黑体",
  },
  { value: 'KaiTi, "STKaiti", serif', label: "楷体" },
  { value: 'FangSong, "STFangsong", serif', label: "仿宋" },
  { value: '"Segoe UI", Arial, sans-serif', label: "Segoe UI" },
  { value: 'Georgia, "Times New Roman", serif', label: "Georgia" },
  {
    value: '"Cascadia Mono", Consolas, monospace',
    label: "等宽字体",
  },
] as const;

export const textEditorFontSizes = [
  { value: "", label: "默认字号" },
  ...[
    8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 20, 24, 28, 32, 36, 48, 64, 72,
    96,
  ].map((size) => ({ value: `${size}px`, label: String(size) })),
] as const;

export type TextEditorStyleBlockType =
  | "paragraph"
  | "h1"
  | "h2"
  | "h3"
  | "quote"
  | "code"
  | "bullet"
  | "number";

export type TextEditorStyleAlignment =
  | ""
  | "left"
  | "center"
  | "right"
  | "justify";

export type TextEditorSavedStyle = Readonly<{
  id: string;
  name: string;
  builtin: boolean;
  blockType: TextEditorStyleBlockType;
  textFormat: number;
  fontFamily: string;
  fontSize: string;
  color: string;
  alignment: TextEditorStyleAlignment;
  indent: number;
}>;

export type TextEditorStyleLibrary = ReadonlyArray<TextEditorSavedStyle>;

export type TextEditorCustomStyleCreation = Readonly<{
  styles: TextEditorStyleLibrary;
  style: TextEditorSavedStyle;
}>;

const builtinStyleIds = ["body", "heading1", "heading2", "heading3"] as const;
const builtinStyleIdSet = new Set<string>(builtinStyleIds);
const fontFamilySet = new Set<string>(
  textEditorFontFamilies.map((option) => option.value),
);
const blockTypes = new Set<TextEditorStyleBlockType>([
  "paragraph",
  "h1",
  "h2",
  "h3",
  "quote",
  "code",
  "bullet",
  "number",
]);
const alignments = new Set<TextEditorStyleAlignment>([
  "",
  "left",
  "center",
  "right",
  "justify",
]);
const customStyleIdPattern = /^custom-[a-z0-9][a-z0-9_-]{0,55}$/u;
const hexadecimalColorPattern = /^#[0-9a-f]{6}$/iu;
const pixelSizePattern = /^(\d{1,2})px$/u;

const defaultBuiltinStyles: ReadonlyArray<TextEditorSavedStyle> = [
  baseStyle("body", "正文", "paragraph", true),
  baseStyle("heading1", "标题 1", "h1", true),
  baseStyle("heading2", "标题 2", "h2", true),
  baseStyle("heading3", "标题 3", "h3", true),
];

export function defaultTextEditorStyleLibrary(): TextEditorStyleLibrary {
  return defaultBuiltinStyles.map((style) => ({ ...style }));
}

export function normalizeTextEditorStyleLibrary(
  source: unknown,
): TextEditorStyleLibrary {
  const candidates = Array.isArray(source) ? source : [];
  const builtins = new Map(
    defaultTextEditorStyleLibrary().map((style) => [style.id, style]),
  );
  const custom: TextEditorSavedStyle[] = [];
  const customIds = new Set<string>();

  for (const candidate of candidates) {
    if (!isRecord(candidate)) continue;
    const candidateId = typeof candidate.id === "string" ? candidate.id : "";
    const builtin = builtins.get(candidateId);
    if (builtin !== undefined) {
      builtins.set(candidateId, normalizeStyle(candidate, builtin));
      continue;
    }
    if (
      custom.length >= TEXT_EDITOR_CUSTOM_STYLE_LIMIT ||
      !customStyleIdPattern.test(candidateId) ||
      customIds.has(candidateId)
    ) {
      continue;
    }
    const fallback = baseStyle(
      candidateId,
      nextCustomName(custom.length + 1),
      "paragraph",
      false,
    );
    custom.push(normalizeStyle(candidate, fallback));
    customIds.add(candidateId);
  }

  return [
    ...builtinStyleIds.map((id) => builtins.get(id) as TextEditorSavedStyle),
    ...custom,
  ];
}

export function readTextEditorStyleLibrary(
  richDocument: unknown,
): TextEditorStyleLibrary {
  if (!isRecord(richDocument)) return defaultTextEditorStyleLibrary();
  const metadata = richDocument[TEXT_EDITOR_STYLE_METADATA_KEY];
  if (
    !isRecord(metadata) ||
    metadata.schemaVersion !== TEXT_EDITOR_STYLE_SCHEMA_VERSION ||
    !Array.isArray(metadata.styles)
  ) {
    return defaultTextEditorStyleLibrary();
  }
  return normalizeTextEditorStyleLibrary(metadata.styles);
}

export function writeTextEditorStyleLibrary(
  richDocument: unknown,
  styles: unknown,
): Record<string, unknown> {
  const document = isRecord(richDocument) ? richDocument : {};
  return {
    ...document,
    [TEXT_EDITOR_STYLE_METADATA_KEY]: {
      schemaVersion: TEXT_EDITOR_STYLE_SCHEMA_VERSION,
      styles: normalizeTextEditorStyleLibrary(styles).map((style) => ({
        ...style,
      })),
    },
  };
}

export function createTextEditorCustomStyle(
  styles: ReadonlyArray<TextEditorSavedStyle>,
  source: Partial<TextEditorSavedStyle> = {},
): TextEditorCustomStyleCreation {
  const normalized = normalizeTextEditorStyleLibrary(styles);
  const customCount = normalized.filter((style) => !style.builtin).length;
  if (customCount >= TEXT_EDITOR_CUSTOM_STYLE_LIMIT) {
    throw new Error("text_editor.style.custom_limit");
  }
  const ids = new Set(normalized.map((style) => style.id));
  let sequence = 1;
  while (ids.has(`custom-${sequence}`)) sequence += 1;
  const id = `custom-${sequence}`;
  const fallback = baseStyle(id, nextCustomName(sequence), "paragraph", false);
  const style = normalizeStyle({ ...source, id, builtin: false }, fallback);
  return { styles: [...normalized, style], style };
}

export function updateTextEditorStyle(
  styles: ReadonlyArray<TextEditorSavedStyle>,
  next: TextEditorSavedStyle,
): TextEditorStyleLibrary {
  const normalized = normalizeTextEditorStyleLibrary(styles);
  const index = normalized.findIndex((style) => style.id === next.id);
  if (index < 0) throw new Error("text_editor.style.not_found");
  const current = normalized[index];
  if (current === undefined) throw new Error("text_editor.style.not_found");
  const replacement = normalizeStyle(
    { ...next, id: current.id, builtin: current.builtin },
    current,
  );
  return normalized.map((style, styleIndex) =>
    styleIndex === index ? replacement : style,
  );
}

export function deleteTextEditorStyle(
  styles: ReadonlyArray<TextEditorSavedStyle>,
  id: string,
): TextEditorStyleLibrary {
  const normalized = normalizeTextEditorStyleLibrary(styles);
  if (builtinStyleIdSet.has(id)) {
    throw new Error("text_editor.style.builtin_delete_forbidden");
  }
  return normalized.filter((style) => style.id !== id);
}

function baseStyle(
  id: string,
  name: string,
  blockType: TextEditorStyleBlockType,
  builtin: boolean,
): TextEditorSavedStyle {
  return {
    id,
    name,
    builtin,
    blockType,
    textFormat: 0,
    fontFamily: "",
    fontSize: "",
    color: "",
    alignment: "",
    indent: 0,
  };
}

function normalizeStyle(
  source: Readonly<Record<string, unknown>>,
  fallback: TextEditorSavedStyle,
): TextEditorSavedStyle {
  return {
    id: fallback.id,
    name: normalizeName(source.name, fallback.name),
    builtin: fallback.builtin,
    blockType: blockTypes.has(source.blockType as TextEditorStyleBlockType)
      ? (source.blockType as TextEditorStyleBlockType)
      : fallback.blockType,
    textFormat: normalizeTextFormat(source.textFormat, fallback.textFormat),
    fontFamily:
      typeof source.fontFamily === "string" &&
      fontFamilySet.has(source.fontFamily)
        ? source.fontFamily
        : fallback.fontFamily,
    fontSize: normalizeFontSize(source.fontSize, fallback.fontSize),
    color: normalizeColor(source.color, fallback.color),
    alignment: alignments.has(source.alignment as TextEditorStyleAlignment)
      ? (source.alignment as TextEditorStyleAlignment)
      : fallback.alignment,
    indent: normalizeIndent(source.indent, fallback.indent),
  };
}

function normalizeName(source: unknown, fallback: string): string {
  if (typeof source !== "string") return fallback;
  const cleaned = Array.from(source)
    .filter((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return codePoint > 31 && (codePoint < 127 || codePoint > 159);
    })
    .join("")
    .trim();
  if (cleaned.length === 0) return fallback;
  return Array.from(cleaned).slice(0, 40).join("");
}

function normalizeTextFormat(source: unknown, fallback: number): number {
  return typeof source === "number" && Number.isFinite(source)
    ? Math.trunc(source) & 0b1_1111
    : fallback;
}

function normalizeFontSize(source: unknown, fallback: string): string {
  if (source === "") return "";
  if (typeof source !== "string") return fallback;
  const match = pixelSizePattern.exec(source);
  if (match === null) return fallback;
  const size = Number(match[1]);
  return size >= 8 && size <= 96 ? `${size}px` : fallback;
}

function normalizeColor(source: unknown, fallback: string): string {
  if (source === "") return "";
  return typeof source === "string" && hexadecimalColorPattern.test(source)
    ? source.toLowerCase()
    : fallback;
}

function normalizeIndent(source: unknown, fallback: number): number {
  if (typeof source !== "number" || !Number.isFinite(source)) return fallback;
  return Math.max(0, Math.min(10, Math.trunc(source)));
}

function nextCustomName(sequence: number): string {
  return `自定义样式 ${sequence}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
