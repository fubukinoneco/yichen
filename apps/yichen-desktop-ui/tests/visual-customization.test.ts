import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { defaultInstanceVisualPreferences } from "../src/design/instance-visual-preferences.js";
import {
  backgroundColorValue,
  backgroundImageValue,
} from "../src/design/visual-preference-style.js";
import {
  defaultGlobalVisualSurfaces,
  normalizeVisualPreferences,
  normalizeVisualSurfaceAppearance,
  transitionVisualBackgroundMode,
  VISUAL_PREFERENCES_SCHEMA_VERSION,
} from "../src/design/visual-preferences.js";
import {
  activeVisualAssetId,
  slideshowNextBoundaryDelay,
} from "../src/design/visual-slideshow.js";
import {
  failedVisualImageCleanupIds,
  mergeVisualImageAssetIdsForImport,
  unreferencedVisualImageAssetIds,
  visualImageAssetUrl,
} from "../src/platform/visual-image-assets.js";

const FIRST = "visual-11111111111111111111111111111111";
const SECOND = "visual-22222222222222222222222222222222";
const THIRD = "visual-33333333333333333333333333333333";

test("visual preferences migrate a legacy desktop image and reject invalid fields", () => {
  const normalized = normalizeVisualPreferences({
    reduceMotion: true,
    surfaces: {
      desktop: {
        color: "red",
        textColor: "#ABCDEF",
        imageAssetId: FIRST,
        imageOpacity: 42,
      },
      taskbar: {
        color: "#123456",
        textColor: "not-a-color",
        imageAssetId: SECOND,
      },
    },
  });
  assert.equal(normalized.schemaVersion, VISUAL_PREFERENCES_SCHEMA_VERSION);
  assert.equal(normalized.theme, "default");
  assert.equal(normalized.reduceMotion, true);
  assert.deepEqual(normalized.surfaces?.desktop, {
    ...defaultGlobalVisualSurfaces.desktop,
    textColor: "#abcdef",
    mode: "image",
    slideshow: {
      ...defaultGlobalVisualSurfaces.desktop.slideshow,
      assetIds: [FIRST],
    },
  });
  assert.deepEqual(normalized.surfaces?.taskbar, {
    ...defaultGlobalVisualSurfaces.taskbar,
    color: "#123456",
  });
});

test("visual theme normalization preserves liuli and fails closed to the default theme", () => {
  assert.equal(
    normalizeVisualPreferences({ reduceMotion: false, theme: "liuli" }).theme,
    "liuli",
  );
  assert.equal(
    normalizeVisualPreferences({ reduceMotion: false, theme: "unknown" }).theme,
    "default",
  );
  assert.equal(
    normalizeVisualPreferences({ reduceMotion: false }).theme,
    "default",
  );
});

test("legacy dark default surfaces migrate without overwriting real customization", () => {
  const normalized = normalizeVisualPreferences({
    schemaVersion: 2,
    reduceMotion: true,
    surfaces: {
      desktop: {
        color: "#202529",
        textColor: "#f5f7f7",
        mode: "slideshow",
        slideshow: { assetIds: [FIRST], intervalSeconds: 30, order: "random" },
      },
      taskbar: { color: "#184258", textColor: "#f2f8fb" },
      identity: { color: "#2b2827", textColor: "#f2f0ef" },
      workspace: { color: "#1d3b32", textColor: "#f0f8f4" },
      systemSubpage: { color: "#20262a", textColor: "#e8edf0" },
    },
  });
  assert.equal(normalized.reduceMotion, true);
  assert.equal(
    normalized.surfaces?.desktop.color,
    defaultGlobalVisualSurfaces.desktop.color,
  );
  assert.equal(
    normalized.surfaces?.desktop.textColor,
    defaultGlobalVisualSurfaces.desktop.textColor,
  );
  assert.equal(normalized.surfaces?.desktop.mode, "slideshow");
  assert.deepEqual(normalized.surfaces?.desktop.slideshow.assetIds, [FIRST]);
  assert.deepEqual(
    normalized.surfaces?.taskbar,
    defaultGlobalVisualSurfaces.taskbar,
  );
  assert.deepEqual(
    normalized.surfaces?.identity,
    defaultGlobalVisualSurfaces.identity,
  );
  assert.deepEqual(
    normalized.surfaces?.workspace,
    defaultGlobalVisualSurfaces.workspace,
  );
  assert.deepEqual(
    normalized.surfaces?.systemSubpage,
    defaultGlobalVisualSurfaces.systemSubpage,
  );

  const customized = normalizeVisualPreferences({
    schemaVersion: 2,
    reduceMotion: false,
    surfaces: {
      identity: { color: "#2b2827", textColor: "#ffffff" },
    },
  });
  assert.deepEqual(customized.surfaces?.identity, {
    color: "#2b2827",
    textColor: "#ffffff",
  });
});

test("background rendering keeps color and image modes mutually exclusive", () => {
  const color = normalizeVisualSurfaceAppearance(
    {
      color: "#123456",
      mode: "color",
      slideshow: { assetIds: [FIRST], intervalSeconds: 30, order: "random" },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(
    backgroundImageValue(color, "https://example.test/image.png"),
    "none",
  );
  assert.deepEqual(color.slideshow.assetIds, []);
  const slideshow = { ...color, mode: "slideshow" as const };
  const value = backgroundImageValue(
    slideshow,
    'http://yichen-visual.localhost/visual-1"quoted',
  );
  assert.match(value, /^url\("/);
  assert.match(value, /%22quoted/);
  assert.doesNotMatch(value, /linear-gradient|rgb\(/);
  assert.equal(backgroundColorValue(color, "#202529"), "#123456");
  assert.equal(backgroundColorValue(slideshow, "#202529"), "#202529");
});

test("image opacity is independently bounded without changing the background mode", () => {
  const translucent = normalizeVisualSurfaceAppearance(
    {
      mode: "image",
      imageOpacity: 0.35,
      slideshow: { assetIds: [FIRST] },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(translucent.mode, "image");
  assert.equal(translucent.imageOpacity, 0.35);
  assert.equal(
    normalizeVisualSurfaceAppearance(
      { ...translucent, imageOpacity: -2 },
      defaultGlobalVisualSurfaces.desktop,
    ).imageOpacity,
    0,
  );
});

test("single image mode always resolves the first cached image without a timer", () => {
  const image = normalizeVisualSurfaceAppearance(
    {
      mode: "image",
      slideshow: {
        assetIds: [FIRST, SECOND],
        intervalSeconds: 10,
        order: "random",
      },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(activeVisualAssetId(image, "desktop", 0), FIRST);
  assert.equal(activeVisualAssetId(image, "desktop", 99_999), FIRST);
  assert.deepEqual(image.slideshow.assetIds, [FIRST]);
  assert.equal(slideshowNextBoundaryDelay([image], 12_500), null);
});

test("slideshow order is stable, bounded, and advances at configured intervals", () => {
  const sequential = normalizeVisualSurfaceAppearance(
    {
      mode: "slideshow",
      slideshow: {
        assetIds: [FIRST, SECOND, THIRD],
        intervalSeconds: 10,
        order: "sequential",
      },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(activeVisualAssetId(sequential, "desktop", 0), FIRST);
  assert.equal(activeVisualAssetId(sequential, "desktop", 10_000), SECOND);
  assert.equal(activeVisualAssetId(sequential, "desktop", 30_000), FIRST);
  assert.equal(slideshowNextBoundaryDelay([sequential], 12_500), 7_500);

  const random = {
    ...sequential,
    slideshow: { ...sequential.slideshow, order: "random" as const },
  };
  const firstCycle = [0, 10_000, 20_000].map((now) =>
    activeVisualAssetId(random, "same-owner", now),
  );
  assert.deepEqual(new Set(firstCycle), new Set([FIRST, SECOND, THIRD]));
  assert.deepEqual(
    firstCycle,
    [0, 10_000, 20_000].map((now) =>
      activeVisualAssetId(random, "same-owner", now),
    ),
  );
});

test("managed visual URLs accept only opaque asset identifiers", () => {
  assert.match(visualImageAssetUrl(FIRST), /yichen-visual/);
  assert.throws(() => visualImageAssetUrl("visual-../../private"));
});

test("replacement and removal identify every unreferenced managed cache entry", () => {
  assert.deepEqual(
    unreferencedVisualImageAssetIds(
      [FIRST, SECOND],
      [SECOND, THIRD],
      new Set([THIRD]),
    ),
    [FIRST],
  );
  assert.deepEqual(
    unreferencedVisualImageAssetIds([FIRST], [], new Set([SECOND])),
    [FIRST, SECOND],
  );
});

test("image imports replace the current set while slideshow imports append", () => {
  assert.deepEqual(
    mergeVisualImageAssetIdsForImport("color", [FIRST], [SECOND, THIRD]),
    [SECOND],
  );
  assert.deepEqual(
    mergeVisualImageAssetIdsForImport("image", [FIRST], [SECOND, THIRD]),
    [SECOND],
  );
  assert.deepEqual(
    mergeVisualImageAssetIdsForImport("slideshow", [FIRST], [SECOND, THIRD]),
    [FIRST, SECOND, THIRD],
  );
});

test("mode transitions remove every cache reference that the new mode cannot use", () => {
  const slideshow = normalizeVisualSurfaceAppearance(
    {
      mode: "slideshow",
      slideshow: { assetIds: [FIRST, SECOND, THIRD] },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  const image = transitionVisualBackgroundMode(slideshow, "image");
  assert.equal(image.mode, "image");
  assert.deepEqual(image.slideshow.assetIds, [FIRST]);
  assert.deepEqual(
    unreferencedVisualImageAssetIds(
      slideshow.slideshow.assetIds,
      image.slideshow.assetIds,
      new Set(),
    ),
    [SECOND, THIRD],
  );

  const color = transitionVisualBackgroundMode(slideshow, "color");
  assert.equal(color.mode, "color");
  assert.deepEqual(color.slideshow.assetIds, []);
  assert.deepEqual(
    unreferencedVisualImageAssetIds(
      slideshow.slideshow.assetIds,
      color.slideshow.assetIds,
      new Set(),
    ),
    [FIRST, SECOND, THIRD],
  );
});

test("image modes can be selected before importing their first cached image", () => {
  const empty = normalizeVisualSurfaceAppearance(
    {
      mode: "slideshow",
      slideshow: { assetIds: [] },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(empty.mode, "slideshow");
  assert.deepEqual(empty.slideshow.assetIds, []);
  assert.equal(backgroundImageValue(empty, null), "none");

  const single = transitionVisualBackgroundMode(
    { ...empty, mode: "color" },
    "image",
  );
  assert.equal(single.mode, "image");
  assert.deepEqual(single.slideshow.assetIds, []);
});

test("every derived default system and instance text token meets WCAG AA", () => {
  const css = readFileSync(
    resolve(process.cwd(), "apps/yichen-desktop-ui/src/styles.css"),
    "utf8",
  );
  const definitions = [
    ...css.matchAll(/--color-text-(secondary|muted|faint): color-mix\(/g),
  ];
  assert.equal(definitions.length, 14);

  for (const definition of definitions) {
    const start = definition.index ?? 0;
    const source = css.slice(start, start + 360);
    const strength = Number(/\)\s+(\d+)%/.exec(source)?.[1] ?? "0") / 100;
    const isInstance = source.includes("--instance-visual-text");
    const textColor = isInstance
      ? defaultInstanceVisualPreferences.viewport.textColor
      : defaultGlobalVisualSurfaces.systemSubpage.textColor;
    const backgrounds = isInstance
      ? [
          defaultInstanceVisualPreferences.viewport.color,
          defaultInstanceVisualPreferences.subpage.color,
        ]
      : [defaultGlobalVisualSurfaces.systemSubpage.color];
    for (const background of backgrounds) {
      const mixed = mixSrgb(textColor, background, strength);
      assert.ok(
        contrastRatio(mixed, hexRgb(background)) >= 4.5,
        `${definition[1]} at ${Math.round(strength * 100)}% on ${background}`,
      );
    }
  }
});

test("default shell semantic text and surface pairs meet WCAG AA", () => {
  const css = readFileSync(
    resolve(process.cwd(), "apps/yichen-desktop-ui/src/design/tokens.css"),
    "utf8",
  );
  const tokens = new Map(
    [...css.matchAll(/--([\w-]+):\s*(#[0-9a-f]{6})/g)].map((match) => [
      match[1],
      match[2],
    ]),
  );
  const pairs = [
    ["color-text-primary", "color-surface-content"],
    ["color-text-secondary", "color-surface-panel"],
    ["color-text-muted", "color-surface-control-strong-hover"],
    ["color-text-faint", "color-surface-control-strong-hover"],
    ["color-text-toolbar", "color-workspace-toolbar"],
    ["color-identity-muted", "color-identity-card"],
    ["color-workspace-muted", "color-workspace-rail"],
    ["color-workspace-item-muted", "color-workspace-rail"],
    ["color-text-on-accent", "color-accent-fill"],
    ["color-text-on-accent", "color-danger-fill"],
  ] as const;

  for (const [foregroundToken, backgroundToken] of pairs) {
    const foreground = tokens.get(foregroundToken);
    const background = tokens.get(backgroundToken);
    assert.ok(foreground, foregroundToken);
    assert.ok(background, backgroundToken);
    assert.ok(
      contrastRatio(hexRgb(foreground), hexRgb(background)) >= 4.5,
      `${foregroundToken} on ${backgroundToken}`,
    );
  }

  const defaultSurfaces = [
    defaultGlobalVisualSurfaces.desktop,
    defaultGlobalVisualSurfaces.taskbar,
    defaultGlobalVisualSurfaces.identity,
    defaultGlobalVisualSurfaces.workspace,
    defaultGlobalVisualSurfaces.systemSubpage,
    defaultInstanceVisualPreferences.viewport,
    defaultInstanceVisualPreferences.subpage,
  ];
  for (const surface of defaultSurfaces) {
    assert.ok(
      contrastRatio(hexRgb(surface.textColor), hexRgb(surface.color)) >= 4.5,
      `${surface.textColor} on ${surface.color}`,
    );
  }
});

test("shell themes use semantic frame tokens and retain the maximized invariant", () => {
  const tokens = readFileSync(
    resolve(process.cwd(), "apps/yichen-desktop-ui/src/design/tokens.css"),
    "utf8",
  );
  const css = readFileSync(
    resolve(process.cwd(), "apps/yichen-desktop-ui/src/styles.css"),
    "utf8",
  );
  assert.match(tokens, /\.authenticated-shell\[data-theme="liuli"\]/);
  assert.match(tokens, /--window-frame-backdrop-filter:\s*blur\(/);
  assert.match(tokens, /--system-layer-backdrop-filter:\s*blur\(/);
  assert.match(tokens, /--shell-chrome-backdrop-filter:\s*blur\(/);
  assert.match(tokens, /--shell-glass-wash:\s*linear-gradient\(/);
  assert.match(
    tokens,
    /\.authenticated-shell\[data-theme="liuli"\]\s*\{[^}]*--window-frame-radius:\s*16px;[^}]*--system-layer-radius:\s*16px;[^}]*--system-layer-radius-raised:\s*20px;/s,
  );
  assert.match(
    tokens,
    /:root\s*\{[^}]*--window-frame-radius:\s*4px;[^}]*--window-frame-shadow:\s*var\(--shadow-window\);/s,
  );
  assert.match(
    tokens,
    /:root\s*\{[^}]*--system-layer-radius:\s*4px;[^}]*--system-layer-radius-raised:\s*6px;[^}]*--system-layer-shadow:\s*var\(--shadow-system-layer\);/s,
  );
  assert.match(css, /\.desktop-window\s*\{[^}]*var\(--window-frame-radius\)/s);
  assert.match(css, /\.full-page-layer\s*\{[^}]*var\(--system-layer-radius\)/s);
  assert.match(
    css,
    /\.desktop-window\[data-maximized="true"\]\s*\{[^}]*border-radius:\s*0;[^}]*box-shadow:\s*none;/s,
  );
  assert.match(css, /@keyframes liuli-edge-flow/);
  assert.match(css, /@keyframes liuli-shell-flow/);
  assert.match(
    css,
    /data-theme="liuli"\][^{]*\.desktop-underlay::before\s*\{[^}]*var\(--visual-desktop-image[^}]*var\(--visual-desktop-image-opacity/s,
  );
  assert.match(
    css,
    /\.identity-workspace-rail\s*\{[^}]*var\(--shell-rail-border\)[^}]*var\(--shell-chrome-backdrop-filter\)/s,
  );
  assert.match(
    css,
    /\.desktop-status-bar\s*\{[^}]*var\(--shell-status-surface\)[^}]*var\(--shell-chrome-backdrop-filter\)/s,
  );
  assert.match(
    css,
    /data-theme="liuli"\]\[data-reduced-motion="true"\][^{]*::after\s*\{[^}]*animation:\s*none;/s,
  );
  assert.match(
    css,
    /\.desktop-window:not\(\[data-maximized="true"\]\)[\s\S]*pointer-events:\s*none;/,
  );
});

test("B042 visual harness loads the authenticated component styles it renders", () => {
  const harness = readFileSync(
    resolve(process.cwd(), "tools/verify/b042-visual-entry.tsx"),
    "utf8",
  );
  assert.match(harness, /visual-customization-settings\.css/);
  assert.match(harness, /conversation-surface\.css/);
});

test("capability registry inherits the unified system subpage palette", () => {
  const css = readFileSync(
    resolve(
      process.cwd(),
      "apps/yichen-desktop-ui/src/components/settings/capability-registry-view.css",
    ),
    "utf8",
  );
  assert.match(css, /\.capability-registry\s*\{[^}]*color:\s*inherit;/s);
  assert.doesNotMatch(css, /--system-page-(?:text|background)-color/);
  assert.doesNotMatch(css, /#17202a|#fff(?:fff)?\b/i);
});

test("cache cleanup keeps rejected and missing results available for retry", () => {
  assert.deepEqual(
    failedVisualImageCleanupIds(
      [FIRST, SECOND, THIRD],
      [
        { status: "fulfilled", value: undefined },
        { status: "rejected", reason: new Error("storage unavailable") },
      ],
    ),
    [SECOND, THIRD],
  );
});

test("missing image URLs expose the system default color rather than a saved custom color", () => {
  const appearance = normalizeVisualSurfaceAppearance(
    {
      color: "#abcdef",
      mode: "image",
      slideshow: { assetIds: [FIRST] },
    },
    defaultGlobalVisualSurfaces.desktop,
  );
  assert.equal(
    backgroundColorValue(appearance, defaultGlobalVisualSurfaces.desktop.color),
    defaultGlobalVisualSurfaces.desktop.color,
  );
  assert.equal(backgroundImageValue(appearance, null), "none");
  assert.match(
    backgroundImageValue(appearance, visualImageAssetUrl(FIRST)),
    /^url\(/,
  );
});

type Rgb = readonly [number, number, number];

function hexRgb(value: string): Rgb {
  return [
    Number.parseInt(value.slice(1, 3), 16),
    Number.parseInt(value.slice(3, 5), 16),
    Number.parseInt(value.slice(5, 7), 16),
  ];
}

function mixSrgb(
  foreground: string,
  background: string,
  strength: number,
): Rgb {
  const from = hexRgb(foreground);
  const to = hexRgb(background);
  return [0, 1, 2].map(
    (index) =>
      (from[index] ?? 0) * strength + (to[index] ?? 0) * (1 - strength),
  ) as unknown as Rgb;
}

function contrastRatio(left: Rgb, right: Rgb): number {
  const bright = relativeLuminance(left);
  const dark = relativeLuminance(right);
  return (Math.max(bright, dark) + 0.05) / (Math.min(bright, dark) + 0.05);
}

function relativeLuminance(rgb: Rgb): number {
  const [red, green, blue] = rgb.map((channel) => {
    const normalized = channel / 255;
    return normalized <= 0.04045
      ? normalized / 12.92
      : ((normalized + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * (red ?? 0) + 0.7152 * (green ?? 0) + 0.0722 * (blue ?? 0);
}
