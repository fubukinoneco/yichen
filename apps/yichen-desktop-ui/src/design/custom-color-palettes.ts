import {
  COLOR_THEMES,
  type ColorPalette,
  resolveConversationBubbleColors,
  snapshotColorPalette,
} from "./color-themes.js";
import {
  parseConversationBubbleColors,
  type VisualPreferences,
  type VisualSolidAppearance,
} from "./visual-preferences.js";

const STORAGE_PREFIX = "yichen.visual-palette-presets.v1.";
const HEX_COLOR = /^#[0-9a-f]{6}$/iu;
export const COLOR_PALETTE_NAME_LIMIT = 32;
export const UNSAVED_PALETTE_LABEL = "自定义配色（未存为方案）";

export type CustomColorPalette = ColorPalette & Readonly<{ name: string }>;

export class ColorPaletteNameError extends Error {}

export function customColorPaletteOption(palette: CustomColorPalette): string {
  return `saved:${paletteNameKey(palette.name)}`;
}

export function loadCustomColorPalettes(
  personId: string,
): readonly CustomColorPalette[] {
  const stored = globalThis.localStorage.getItem(storageKey(personId));
  return stored === null ? [] : decodePalettes(stored);
}

export function createCustomColorPalette(
  personId: string,
  inputName: string,
  preferences: VisualPreferences,
): Readonly<{
  palette: CustomColorPalette;
  palettes: readonly CustomColorPalette[];
}> {
  const name = inputName.trim();
  if (name.length === 0) throw new ColorPaletteNameError("请输入方案名称。");
  if (!validName(name)) {
    throw new ColorPaletteNameError(
      `名称最多 ${COLOR_PALETTE_NAME_LIMIT} 字，不能包含控制字符。`,
    );
  }

  const key = storageKey(personId);
  const storage = globalThis.localStorage;
  const stored = storage.getItem(key);
  // Re-read on confirmation so an older open selector cannot replace newer schemes.
  const existing = stored === null ? [] : decodePalettes(stored);
  const nameKey = paletteNameKey(name);
  if (
    reservedNameKeys.has(nameKey) ||
    existing.some((palette) => paletteNameKey(palette.name) === nameKey)
  ) {
    throw new ColorPaletteNameError("该方案名称已被使用。");
  }

  const palette = { name, ...snapshotColorPalette(preferences) };
  const palettes = [...existing, palette];
  storage.setItem(key, JSON.stringify(palettes));
  return { palette, palettes };
}

const reservedNameKeys = new Set(
  [
    ...COLOR_THEMES.map(({ name }) => name),
    `${COLOR_THEMES[0].name}（默认）`,
    UNSAVED_PALETTE_LABEL,
  ].map(paletteNameKey),
);

function storageKey(personId: string): string {
  if (!/^[0-9a-f]{64}$/u.test(personId))
    throw new Error("invalid person identifier");
  return `${STORAGE_PREFIX}${personId}`;
}

function paletteNameKey(name: string): string {
  return name.normalize("NFKC").trim().toLowerCase();
}

function validName(name: unknown): name is string {
  return (
    typeof name === "string" &&
    name.trim() === name &&
    name.length > 0 &&
    name.length <= COLOR_PALETTE_NAME_LIMIT &&
    !/[\p{Cc}\p{Cf}]/u.test(name)
  );
}

function decodePalettes(stored: string): readonly CustomColorPalette[] {
  const value: unknown = JSON.parse(stored);
  if (!Array.isArray(value)) throw new Error("invalid palette catalogue");
  const names = new Set(reservedNameKeys);
  return value.map((item: unknown) => {
    if (
      !isRecord(item) ||
      !validName(item.name) ||
      (item.theme !== "default" && item.theme !== "liuli") ||
      !isRecord(item.colors)
    ) {
      throw new Error("invalid saved palette");
    }
    const key = paletteNameKey(item.name);
    if (names.has(key)) throw new Error("duplicate saved palette name");
    names.add(key);
    const { desktop, taskbar, identity, workspace, systemSubpage } =
      item.colors;
    const colors = {
      desktop: decodeColorPair(desktop),
      taskbar: decodeColorPair(taskbar),
      identity: decodeColorPair(identity),
      workspace: decodeColorPair(workspace),
      systemSubpage: decodeColorPair(systemSubpage),
    };
    const conversationBubbleColors = parseConversationBubbleColors(
      item.conversationBubbleColors,
    );
    if (
      item.conversationBubbleColors !== undefined &&
      (conversationBubbleColors.assistant === undefined ||
        conversationBubbleColors.user === undefined)
    ) {
      throw new Error("invalid saved palette bubble color");
    }
    return {
      name: item.name,
      theme: item.theme,
      colors,
      conversationBubbleColors: resolveConversationBubbleColors(
        { theme: item.theme, conversationBubbleColors },
        colors.systemSubpage,
      ),
    };
  });
}

function decodeColorPair(value: unknown): VisualSolidAppearance {
  if (
    !isRecord(value) ||
    typeof value.color !== "string" ||
    !HEX_COLOR.test(value.color) ||
    typeof value.textColor !== "string" ||
    !HEX_COLOR.test(value.textColor)
  ) {
    throw new Error("invalid saved palette color");
  }
  return {
    color: value.color.toLowerCase(),
    textColor: value.textColor.toLowerCase(),
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
