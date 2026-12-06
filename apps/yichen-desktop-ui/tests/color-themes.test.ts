import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";

import {
  applyColorPalette,
  applyColorTheme,
  COLOR_THEMES,
  conversationBubbleTextColor,
  resolveColorScheme,
  resolveColorTheme,
  resolveConversationBubbleColors,
  snapshotColorPalette,
} from "../src/design/color-themes.js";
import {
  ColorPaletteNameError,
  createCustomColorPalette,
  customColorPaletteOption,
  loadCustomColorPalettes,
} from "../src/design/custom-color-palettes.js";
import {
  defaultGlobalVisualSurfaces,
  defaultVisualPreferences,
  resolveDisplayVisualSurfaces,
  resolveGlobalVisualSurfaces,
  type VisualPreferences,
  visualSurfaceIds,
} from "../src/design/visual-preferences.js";

const personId = "a".repeat(64);
const wallpaper = {
  mode: "slideshow" as const,
  imageOpacity: 0.62,
  slideshow: {
    assetIds: [`visual-${"1".repeat(32)}`, `visual-${"2".repeat(32)}`],
    intervalSeconds: 30,
    order: "random" as const,
  },
};
const wallpaperPreferences: VisualPreferences = {
  ...defaultVisualPreferences,
  reduceMotion: true,
  surfaces: {
    ...defaultGlobalVisualSurfaces,
    desktop: { ...defaultGlobalVisualSurfaces.desktop, ...wallpaper },
  },
};

test("the four presets have stable order, surface colors, and material", () => {
  assert.deepEqual(
    COLOR_THEMES.map(({ id, name, theme }) => [id, name, theme]),
    [
      ["qionghua-white", "琼花白", "default"],
      ["cream-mint", "奶油薄荷", "default"],
      ["night", "黑夜", "default"],
      ["liuli", "琉璃风", "liuli"],
    ],
  );
  assert.deepEqual(
    COLOR_THEMES.map(({ colors }) =>
      visualSurfaceIds.map((id) => colors[id].color),
    ),
    [
      ["#f0f1f2", "#eef0f2", "#f3f4f5", "#f7f8fa", "#fcfcfc"],
      ["#e5ebe5", "#dce9e2", "#e7eee8", "#f3f4ee", "#fafbf7"],
      ["#222526", "#303335", "#333738", "#2b2f30", "#2b2d2f"],
      ["#dcecf8", "#e9f5ff", "#eef8ff", "#eff8ff", "#f7fbff"],
    ],
  );
  assert.equal(resolveColorTheme(defaultVisualPreferences), "qionghua-white");
  for (const preset of COLOR_THEMES) {
    const applied = applyColorTheme(wallpaperPreferences, preset.id);
    assert.equal(resolveColorTheme(applied), preset.id);
    assert.equal(
      resolveColorScheme(applied),
      preset.id === "night" ? "dark" : "light",
    );
    assert.equal(applied.reduceMotion, true);
    const { desktop } = resolveGlobalVisualSurfaces(applied);
    assert.deepEqual(
      {
        mode: desktop.mode,
        imageOpacity: desktop.imageOpacity,
        slideshow: desktop.slideshow,
      },
      wallpaper,
    );
    for (const { color, textColor } of Object.values(preset.colors)) {
      const luminances = [
        relativeLuminance(color),
        relativeLuminance(textColor),
      ];
      assert.ok(
        (Math.max(...luminances) + 0.05) / (Math.min(...luminances) + 0.05) >=
          4.5,
      );
    }
  }
});

test("palette identity depends on actual color pairs as well as material", () => {
  const night = applyColorTheme(defaultVisualPreferences, "night");
  const surfaces = resolveGlobalVisualSurfaces(night);
  const custom = {
    ...night,
    surfaces: {
      ...surfaces,
      taskbar: { ...surfaces.taskbar, color: "#222222" },
    },
  };
  assert.equal(resolveColorTheme(custom), "custom");
  assert.equal(resolveColorScheme(custom), "dark");
  assert.equal(
    resolveColorTheme({ ...defaultVisualPreferences, theme: "liuli" }),
    "custom",
  );
});

test("all themes use distinct light bubbles and older preferences inherit the correct pair", () => {
  const colors = new Set<string>();
  for (const theme of COLOR_THEMES) {
    const { conversationBubbleColors, ...older } = applyColorTheme(wallpaperPreferences, theme.id);
    const { systemSubpage } = resolveGlobalVisualSurfaces(older);
    assert.deepEqual(resolveConversationBubbleColors(older, systemSubpage), conversationBubbleColors);
    assert.equal(resolveColorTheme(older), theme.id);
    for (const color of Object.values(theme.conversationBubbleColors)) {
      assert.ok(relativeLuminance(color) >= 0.65);
      assert.ok(bubbleContrast(color) >= 4.5);
      assert.ok(!colors.has(color));
      colors.add(color);
    }
  }
});

test("one edited bubble does not change the other or alter the chosen background for readability", () => {
  const night = applyColorTheme(wallpaperPreferences, "night");
  const custom = { ...night, conversationBubbleColors: { assistant: "#53455e" } };
  assert.deepEqual(snapshotColorPalette(custom).conversationBubbleColors, {
    assistant: "#53455e",
    user: COLOR_THEMES[2].conversationBubbleColors.user,
  });
  assert.equal(resolveColorTheme(custom), "custom");
  assert.equal(conversationBubbleTextColor("#53455e"), "#ffffff");
  for (const background of ["#111c25", "#737373", "#787878", "#808080", "#858585", "#fff9e3"]) {
    assert.ok(bubbleContrast(background) >= 4.5, background);
  }
});

test("only the exact legacy Qionghua White palette projects the updated colors", () => {
  const legacy: VisualPreferences = {
    ...wallpaperPreferences,
    surfaces: {
      desktop: { ...wallpaper, color: "#f0f2f4", textColor: "#000000" },
      taskbar: { color: "#f3f4f6", textColor: "#000000" },
      identity: { color: "#f3f4f5", textColor: "#000000" },
      workspace: { color: "#f8f9fa", textColor: "#000000" },
      systemSubpage: { color: "#ffffff", textColor: "#000000" },
    },
  };
  assert.equal(resolveColorTheme(legacy), "qionghua-white");
  assert.deepEqual(resolveDisplayVisualSurfaces(legacy), resolveGlobalVisualSurfaces(wallpaperPreferences));
  assert.deepEqual(resolveGlobalVisualSurfaces(legacy), legacy.surfaces);
  assert.equal(snapshotColorPalette(legacy).colors.systemSubpage.color, "#ffffff");
  const beforeChrome = { ...wallpaperPreferences, surfaces: { ...resolveGlobalVisualSurfaces(wallpaperPreferences),
    taskbar: { color: "#f6f7f8", textColor: "#2c3035" } } };
  assert.equal(resolveColorTheme(beforeChrome), "qionghua-white");
  assert.deepEqual(resolveDisplayVisualSurfaces(beforeChrome), resolveGlobalVisualSurfaces(wallpaperPreferences));
  assert.equal(resolveGlobalVisualSurfaces(beforeChrome).taskbar.color, "#f6f7f8");
  const custom = { ...legacy, surfaces: { ...resolveGlobalVisualSurfaces(legacy),
    systemSubpage: { color: "#fffffe", textColor: "#000000" } } };
  for (const value of [custom, { ...legacy, theme: "liuli" as const }]) {
    assert.equal(resolveColorTheme(value), "custom");
    assert.deepEqual(resolveDisplayVisualSurfaces(value), value.surfaces);
  }
});

test("named palettes save only colors and material, are reloaded per identity, and preserve wallpaper when applied", (context) => {
  const entries = usePaletteStorage(context);
  const liuli = applyColorTheme(wallpaperPreferences, "liuli");
  const { palette } = createCustomColorPalette(personId, "  晨间  ", liuli);
  assert.equal(palette.name, "晨间");
  assert.equal(palette.theme, "liuli");
  assert.equal(customColorPaletteOption(palette), "saved:晨间");
  assert.deepEqual(Object.keys(palette.colors.desktop).sort(), [
    "color",
    "textColor",
  ]);
  assert.deepEqual(loadCustomColorPalettes(personId), [palette]);
  assert.deepEqual(loadCustomColorPalettes("b".repeat(64)), []);

  const night = applyColorTheme(wallpaperPreferences, "night");
  assert.deepEqual(applyColorPalette(night, palette), liuli);
  const { palettes } = createCustomColorPalette(personId, "晚间", night);
  assert.deepEqual(
    palettes.map(({ name }) => name),
    ["晨间", "晚间"],
  );
  assert.equal(entries.size, 1);
});

test("legacy named palettes gain matching bubbles without rewriting stored colors and new schemes keep bubble edits", (context) => {
  const entries = usePaletteStorage(context);
  const { name, theme, colors } = COLOR_THEMES[1];
  const key = `yichen.visual-palette-presets.v1.${personId}`;
  const older = JSON.stringify([{ name: `${name}方案`, theme, colors }]);
  entries.set(key, older);
  const [palette] = loadCustomColorPalettes(personId);
  assert.deepEqual(palette?.colors, colors);
  assert.deepEqual(palette?.conversationBubbleColors, COLOR_THEMES[1].conversationBubbleColors);
  assert.equal(entries.get(key), older);

  const custom = {
    ...wallpaperPreferences,
    conversationBubbleColors: { assistant: "#e7dbe6", user: "#e4eac6" },
  };
  const saved = createCustomColorPalette(personId, "春季", custom);
  assert.deepEqual(loadCustomColorPalettes(personId)[1], saved.palette);
  assert.deepEqual(saved.palette.conversationBubbleColors, custom.conversationBubbleColors);
});

test("invalid, reserved, or duplicate palette names cannot modify saved schemes", (context) => {
  const entries = usePaletteStorage(context);
  createCustomColorPalette(personId, "Night shift", defaultVisualPreferences);
  const original = new Map(entries);
  for (const name of [
    "",
    "   ",
    "琼花白",
    "琼花白(默认)",
    "奶油薄荷",
    "\u202e变向",
    "a".repeat(33),
    "ＮＩＧＨＴ ＳＨＩＦＴ",
  ]) {
    assert.throws(
      () => createCustomColorPalette(personId, name, defaultVisualPreferences),
      ColorPaletteNameError,
    );
  }
  assert.throws(
    () => createCustomColorPalette("shared", "晨间", defaultVisualPreferences),
    /invalid person identifier/u,
  );
  assert.deepEqual(entries, original);
});

test("a corrupted palette catalogue is not overwritten", (context) => {
  const entries = usePaletteStorage(context);
  const key = `yichen.visual-palette-presets.v1.${personId}`;
  const corrupt = '[{"name":"晨间","theme":"default","colors":{}}]';
  entries.set(key, corrupt);
  assert.throws(
    () => loadCustomColorPalettes(personId),
    /invalid saved palette color/u,
  );
  assert.throws(
    () =>
      createCustomColorPalette(personId, "新的方案", defaultVisualPreferences),
    /invalid saved palette color/u,
  );
  assert.equal(entries.get(key), corrupt);
});

function usePaletteStorage(context: TestContext): Map<string, string> {
  const entries = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => entries.get(key) ?? null,
      setItem: (key: string, value: string) => entries.set(key, value),
    },
  });
  context.after(() => {
    if (original === undefined)
      Reflect.deleteProperty(globalThis, "localStorage");
    else Object.defineProperty(globalThis, "localStorage", original);
  });
  return entries;
}

function relativeLuminance(hex: string): number {
  return [0.2126, 0.7152, 0.0722].reduce((sum, weight, index) => {
    const start = 1 + index * 2;
    const channel = Number.parseInt(hex.slice(start, start + 2), 16) / 255;
    return (
      sum +
      weight *
        (channel <= 0.04045
          ? channel / 12.92
          : ((channel + 0.055) / 1.055) ** 2.4)
    );
  }, 0);
}

function bubbleContrast(color: string): number {
  const background = relativeLuminance(color);
  const text = relativeLuminance(conversationBubbleTextColor(color));
  return (Math.max(background, text) + 0.05) / (Math.min(background, text) + 0.05);
}
