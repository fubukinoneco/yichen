import {
  defaultGlobalVisualColors,
  resolveDisplayVisualSurfaces,
  resolveGlobalVisualSurfaces,
  type ConversationBubbleColors,
  type GlobalVisualSurfaces,
  type VisualPreferences,
  type VisualSolidAppearance,
  type VisualSurfaceId,
  type VisualThemeId,
  visualSurfaceIds,
} from "./visual-preferences.js";

export type ColorPalette = Readonly<{
  theme: VisualThemeId;
  colors: Readonly<Record<VisualSurfaceId, VisualSolidAppearance>>;
  conversationBubbleColors: ConversationBubbleColors;
}>;

const NIGHT_TEXT = "#f5f6f5";

export const COLOR_THEMES = [
  {
    id: "qionghua-white",
    name: "琼花白",
    theme: "default",
    colors: defaultGlobalVisualColors,
    conversationBubbleColors: { assistant: "#f0f1f3", user: "#e0ebf6" },
  },
  {
    id: "cream-mint",
    name: "奶油薄荷",
    theme: "default",
    colors: {
      desktop: { color: "#e5ebe5", textColor: "#000000" },
      taskbar: { color: "#dce9e2", textColor: "#000000" },
      identity: { color: "#e7eee8", textColor: "#000000" },
      workspace: { color: "#f3f4ee", textColor: "#000000" },
      systemSubpage: { color: "#fafbf7", textColor: "#000000" },
    },
    conversationBubbleColors: { assistant: "#f4eddf", user: "#deeee1" },
  },
  {
    id: "night",
    name: "黑夜",
    theme: "default",
    colors: {
      desktop: { color: "#222526", textColor: NIGHT_TEXT },
      taskbar: { color: "#303335", textColor: NIGHT_TEXT },
      identity: { color: "#333738", textColor: NIGHT_TEXT },
      workspace: { color: "#2b2f30", textColor: NIGHT_TEXT },
      systemSubpage: { color: "#2b2d2f", textColor: NIGHT_TEXT },
    },
    conversationBubbleColors: { assistant: "#e5e9ec", user: "#d6e7ed" },
  },
  {
    id: "liuli",
    name: "琉璃风",
    theme: "liuli",
    colors: {
      desktop: { color: "#dcecf8", textColor: "#000000" },
      taskbar: { color: "#e9f5ff", textColor: "#000000" },
      identity: { color: "#eef8ff", textColor: "#000000" },
      workspace: { color: "#eff8ff", textColor: "#000000" },
      systemSubpage: { color: "#f7fbff", textColor: "#000000" },
    },
    conversationBubbleColors: { assistant: "#eeeaf8", user: "#d5ebfa" },
  },
] as const satisfies readonly (ColorPalette & { id: string; name: string })[];

export type ColorThemeId = (typeof COLOR_THEMES)[number]["id"];

export function resolveColorTheme(
  preferences: VisualPreferences,
): ColorThemeId | "custom" {
  const palette = surfacePalette(
    preferences,
    resolveDisplayVisualSurfaces(preferences),
  );
  return (
    COLOR_THEMES.find((theme) => colorPalettesEqual(theme, palette))?.id ??
    "custom"
  );
}

export function applyColorTheme(
  preferences: VisualPreferences,
  id: ColorThemeId,
): VisualPreferences {
  const palette = COLOR_THEMES.find((theme) => theme.id === id);
  return palette === undefined
    ? preferences
    : applyColorPalette(preferences, palette);
}

export function snapshotColorPalette(
  preferences: VisualPreferences,
): ColorPalette {
  return surfacePalette(preferences, resolveGlobalVisualSurfaces(preferences));
}

function surfacePalette(
  preferences: VisualPreferences,
  { desktop, ...solidSurfaces }: GlobalVisualSurfaces,
): ColorPalette {
  return {
    theme: preferences.theme ?? "default",
    colors: {
      ...solidSurfaces,
      desktop: { color: desktop.color, textColor: desktop.textColor },
    },
    conversationBubbleColors: resolveConversationBubbleColors(
      preferences,
      solidSurfaces.systemSubpage,
    ),
  };
}

export function colorPalettesEqual(
  left: ColorPalette,
  right: ColorPalette,
): boolean {
  return (
    left.theme === right.theme &&
    left.conversationBubbleColors.assistant ===
      right.conversationBubbleColors.assistant &&
    left.conversationBubbleColors.user === right.conversationBubbleColors.user &&
    visualSurfaceIds.every(
      (id) =>
        left.colors[id].color === right.colors[id].color &&
        left.colors[id].textColor === right.colors[id].textColor,
    )
  );
}

export function applyColorPalette(
  preferences: VisualPreferences,
  palette: ColorPalette,
): VisualPreferences {
  const { desktop } = resolveGlobalVisualSurfaces(preferences);
  return {
    ...preferences,
    theme: palette.theme,
    conversationBubbleColors: palette.conversationBubbleColors,
    surfaces: {
      ...palette.colors,
      desktop: {
        ...desktop,
        color: palette.colors.desktop.color,
        textColor: palette.colors.desktop.textColor,
      },
    },
  };
}

export function resolveColorScheme(
  preferences: VisualPreferences,
): "dark" | "light" {
  const { color } = resolveDisplayVisualSurfaces(preferences).systemSubpage;
  return relativeLuminance(color) <= 0.18 ? "dark" : "light";
}

export function resolveConversationBubbleColors(
  { theme = "default", conversationBubbleColors }: Pick<
    VisualPreferences,
    "theme" | "conversationBubbleColors"
  >,
  systemSubpage: VisualSolidAppearance,
): ConversationBubbleColors {
  const { assistant, user } = conversationBubbleColors ?? {};
  if (assistant !== undefined && user !== undefined) return { assistant, user };
  const preset = COLOR_THEMES.find(
    (item) => item.theme === theme &&
      item.colors.systemSubpage.color === systemSubpage.color,
  );
  const fallbackId = theme === "liuli"
    ? "liuli"
    : relativeLuminance(systemSubpage.color) <= 0.18
      ? "night"
      : "qionghua-white";
  const defaults = (preset ??
    COLOR_THEMES.find((item) => item.id === fallbackId) ??
    COLOR_THEMES[0]).conversationBubbleColors;
  return {
    assistant: assistant ?? defaults.assistant,
    user: user ?? defaults.user,
  };
}

export function conversationBubbleTextColor(backgroundColor: string): string {
  const luminance = relativeLuminance(backgroundColor) + 0.05;
  const graphite = defaultGlobalVisualColors.systemSubpage.textColor;
  if (luminance / (relativeLuminance(graphite) + 0.05) >= 4.5) return graphite;
  return luminance / 0.05 >= 1.05 / luminance ? "#000000" : "#ffffff";
}

function relativeLuminance(color: string): number {
  return [0.2126, 0.7152, 0.0722].reduce((sum, weight, index) => {
    const offset = 1 + index * 2;
    const srgb = Number.parseInt(color.slice(offset, offset + 2), 16) / 255;
    const linear =
      srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
    return sum + weight * linear;
  }, 0);
}
