export const VISUAL_PREFERENCES_SCHEMA_VERSION = 6;
export const VISUAL_SLIDESHOW_MAX_ASSETS = 32;
export const VISUAL_SLIDESHOW_MIN_INTERVAL_SECONDS = 10;
export const VISUAL_SLIDESHOW_MAX_INTERVAL_SECONDS = 86_400;

const LIGHT_DEFAULTS_SCHEMA_VERSION = 5;

export const visualSurfaceIds = [
  "desktop",
  "taskbar",
  "identity",
  "workspace",
  "systemSubpage",
] as const;

export const solidVisualSurfaceIds = [
  "taskbar",
  "identity",
  "workspace",
  "systemSubpage",
] as const;

export type VisualSurfaceId = (typeof visualSurfaceIds)[number];
export type SolidVisualSurfaceId = (typeof solidVisualSurfaceIds)[number];
export type VisualSlideshowOrder = "sequential" | "random";
export type VisualBackgroundMode = "color" | "image" | "slideshow";
export type VisualThemeId = "default" | "liuli";
export type ConversationBubbleRole = "assistant" | "user";
export type ConversationBubbleColors = Readonly<
  Record<ConversationBubbleRole, string>
>;

export type VisualSolidAppearance = Readonly<{
  color: string;
  textColor: string;
}>;

export type VisualSlideshow = Readonly<{
  assetIds: readonly string[];
  intervalSeconds: number;
  order: VisualSlideshowOrder;
}>;

export type VisualBackgroundAppearance = VisualSolidAppearance &
  Readonly<{
    mode: VisualBackgroundMode;
    imageOpacity: number;
    slideshow: VisualSlideshow;
  }>;

export type GlobalVisualSurfaces = Readonly<{
  desktop: VisualBackgroundAppearance;
  taskbar: VisualSolidAppearance;
  identity: VisualSolidAppearance;
  workspace: VisualSolidAppearance;
  systemSubpage: VisualSolidAppearance;
}>;

export type VisualPreferences = Readonly<{
  schemaVersion?: number;
  /** Optional only for source compatibility with preferences saved before themes. */
  theme?: VisualThemeId;
  reduceMotion: boolean;
  /** Optional only for source compatibility with the pre-appearance contract. */
  surfaces?: GlobalVisualSurfaces;
  /** Missing colors inherit the selected palette, including older preferences. */
  conversationBubbleColors?: Partial<ConversationBubbleColors>;
}>;

const emptySlideshow: VisualSlideshow = {
  assetIds: [],
  intervalSeconds: 300,
  order: "sequential",
};

const legacyDarkDefaultSurfaces = {
  desktop: { color: "#202529", textColor: "#f5f7f7" },
  taskbar: { color: "#184258", textColor: "#f2f8fb" },
  identity: { color: "#2b2827", textColor: "#f2f0ef" },
  workspace: { color: "#1d3b32", textColor: "#f0f8f4" },
  systemSubpage: { color: "#20262a", textColor: "#e8edf0" },
} satisfies Record<VisualSurfaceId, VisualSolidAppearance>;

const previousQionghuaWhiteColors = {
  desktop: { color: "#f0f2f4", textColor: "#000000" },
  taskbar: { color: "#f3f4f6", textColor: "#000000" },
  identity: { color: "#f3f4f5", textColor: "#000000" },
  workspace: { color: "#f8f9fa", textColor: "#000000" },
  systemSubpage: { color: "#ffffff", textColor: "#000000" },
} as const;

export const defaultGlobalVisualColors = {
  desktop: { color: "#f0f1f2", textColor: "#2c3035" },
  taskbar: { color: "#eef0f2", textColor: "#2c3035" },
  identity: { color: "#f3f4f5", textColor: "#2c3035" },
  workspace: { color: "#f7f8fa", textColor: "#2c3035" },
  systemSubpage: { color: "#fcfcfc", textColor: "#2c3035" },
} as const satisfies Record<VisualSurfaceId, VisualSolidAppearance>;

const qionghuaBeforeChromeRefinement = {
  ...defaultGlobalVisualColors,
  taskbar: { color: "#f6f7f8", textColor: "#2c3035" },
} as const;

export const defaultGlobalVisualSurfaces: GlobalVisualSurfaces = {
  ...defaultGlobalVisualColors,
  desktop: {
    ...defaultGlobalVisualColors.desktop,
    mode: "color",
    imageOpacity: 1,
    slideshow: emptySlideshow,
  },
};

export const defaultVisualPreferences: VisualPreferences = {
  schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
  theme: "default",
  reduceMotion: false,
  surfaces: defaultGlobalVisualSurfaces,
};

export function normalizeVisualPreferences(
  value: unknown,
  reduceMotionFallback = defaultVisualPreferences.reduceMotion,
): VisualPreferences {
  const source = isRecord(value) ? value : {};
  const migrateLegacyDefaults =
    typeof source.schemaVersion !== "number" ||
    source.schemaVersion < LIGHT_DEFAULTS_SCHEMA_VERSION;
  const conversationBubbleColors = parseConversationBubbleColors(
    source.conversationBubbleColors,
  );
  return {
    schemaVersion: VISUAL_PREFERENCES_SCHEMA_VERSION,
    theme: source.theme === "liuli" ? "liuli" : "default",
    reduceMotion:
      typeof source.reduceMotion === "boolean"
        ? source.reduceMotion
        : reduceMotionFallback,
    surfaces: normalizeGlobalVisualSurfaces(
      source.surfaces,
      migrateLegacyDefaults,
    ),
    ...(conversationBubbleColors.assistant === undefined &&
    conversationBubbleColors.user === undefined
      ? {}
      : { conversationBubbleColors }),
  };
}

export function parseConversationBubbleColors(
  value: unknown,
): Partial<ConversationBubbleColors> {
  const source = isRecord(value) ? value : {};
  const assistant = parseHexColor(source.assistant);
  const user = parseHexColor(source.user);
  return {
    ...(assistant === undefined ? {} : { assistant }),
    ...(user === undefined ? {} : { user }),
  };
}

export function resolveGlobalVisualSurfaces(
  preferences: VisualPreferences,
): GlobalVisualSurfaces {
  return normalizeGlobalVisualSurfaces(preferences.surfaces);
}

export function resolveDisplayVisualSurfaces(preferences: VisualPreferences): GlobalVisualSurfaces {
  const surfaces = resolveGlobalVisualSurfaces(preferences);
  if (preferences.theme === "liuli" ||
    ![previousQionghuaWhiteColors, qionghuaBeforeChromeRefinement].some(palette =>
      visualSurfaceIds.every(id => surfaces[id].color === palette[id].color && surfaces[id].textColor === palette[id].textColor),
    )) return surfaces;
  // Old preferences store colors, not the preset ID. Project only the exact old palette without changing storage.
  return { ...defaultGlobalVisualColors, desktop: { ...surfaces.desktop, ...defaultGlobalVisualColors.desktop } };
}

export function normalizeVisualSurfaceAppearance(
  value: unknown,
  fallback: VisualBackgroundAppearance,
): VisualBackgroundAppearance {
  const source = isRecord(value) ? value : {};
  const slideshowSource = isRecord(source.slideshow) ? source.slideshow : {};
  const legacyAssetId = normalizeAssetId(source.imageAssetId);
  const assetIds = normalizeAssetIds(
    slideshowSource.assetIds,
    legacyAssetId === null ? [] : [legacyAssetId],
  );
  const requestedMode =
    source.mode === "color" ||
    source.mode === "image" ||
    source.mode === "slideshow"
      ? source.mode
      : legacyAssetId === null
        ? fallback.mode
        : "image";
  const retainedAssetIds = visualAssetIdsForMode(requestedMode, assetIds);
  return {
    ...normalizeVisualSolidAppearance(source, fallback),
    mode: requestedMode,
    imageOpacity: normalizeOpacity(source.imageOpacity, fallback.imageOpacity),
    slideshow: {
      assetIds: retainedAssetIds,
      intervalSeconds: normalizeInteger(
        slideshowSource.intervalSeconds,
        fallback.slideshow.intervalSeconds,
        VISUAL_SLIDESHOW_MIN_INTERVAL_SECONDS,
        VISUAL_SLIDESHOW_MAX_INTERVAL_SECONDS,
      ),
      order:
        slideshowSource.order === "random" ||
        slideshowSource.order === "sequential"
          ? slideshowSource.order
          : fallback.slideshow.order,
    },
  };
}

export function transitionVisualBackgroundMode(
  appearance: VisualBackgroundAppearance,
  requestedMode: VisualBackgroundMode,
): VisualBackgroundAppearance {
  const assetIds = visualAssetIdsForMode(
    requestedMode,
    appearance.slideshow.assetIds,
  );
  return {
    ...appearance,
    mode: requestedMode,
    slideshow: { ...appearance.slideshow, assetIds },
  };
}

export function normalizeOpacity(value: unknown, fallback = 1): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(0, Math.min(1, value))
    : fallback;
}

export function normalizeVisualSolidAppearance(
  value: unknown,
  fallback: VisualSolidAppearance,
): VisualSolidAppearance {
  const source = isRecord(value) ? value : {};
  return {
    color: normalizeHexColor(source.color, fallback.color),
    textColor: normalizeHexColor(source.textColor, fallback.textColor),
  };
}

function normalizeGlobalVisualSurfaces(
  value: unknown,
  migrateLegacyDefaults = false,
): GlobalVisualSurfaces {
  const source = isRecord(value) ? value : {};
  return {
    desktop: normalizeVisualSurfaceAppearance(
      migrateLegacyDefaultAppearance(
        source.desktop,
        legacyDarkDefaultSurfaces.desktop,
        defaultGlobalVisualSurfaces.desktop,
        migrateLegacyDefaults,
      ),
      defaultGlobalVisualSurfaces.desktop,
    ),
    taskbar: normalizeVisualSolidAppearance(
      migrateLegacyDefaultAppearance(
        source.taskbar,
        legacyDarkDefaultSurfaces.taskbar,
        defaultGlobalVisualSurfaces.taskbar,
        migrateLegacyDefaults,
      ),
      defaultGlobalVisualSurfaces.taskbar,
    ),
    identity: normalizeVisualSolidAppearance(
      migrateLegacyDefaultAppearance(
        source.identity,
        legacyDarkDefaultSurfaces.identity,
        defaultGlobalVisualSurfaces.identity,
        migrateLegacyDefaults,
      ),
      defaultGlobalVisualSurfaces.identity,
    ),
    workspace: normalizeVisualSolidAppearance(
      migrateLegacyDefaultAppearance(
        source.workspace,
        legacyDarkDefaultSurfaces.workspace,
        defaultGlobalVisualSurfaces.workspace,
        migrateLegacyDefaults,
      ),
      defaultGlobalVisualSurfaces.workspace,
    ),
    systemSubpage: normalizeVisualSolidAppearance(
      migrateLegacyDefaultAppearance(
        source.systemSubpage,
        legacyDarkDefaultSurfaces.systemSubpage,
        defaultGlobalVisualSurfaces.systemSubpage,
        migrateLegacyDefaults,
      ),
      defaultGlobalVisualSurfaces.systemSubpage,
    ),
  };
}

function migrateLegacyDefaultAppearance(
  value: unknown,
  legacy: VisualSolidAppearance,
  replacement: VisualSolidAppearance,
  enabled: boolean,
): unknown {
  if (!enabled || !isRecord(value)) return value;
  const color =
    typeof value.color === "string" ? value.color.toLowerCase() : "";
  const textColor =
    typeof value.textColor === "string" ? value.textColor.toLowerCase() : "";
  if (color !== legacy.color || textColor !== legacy.textColor) return value;
  return {
    ...value,
    color: replacement.color,
    textColor: replacement.textColor,
  };
}

function normalizeAssetIds(
  value: unknown,
  fallback: readonly string[],
): readonly string[] {
  const source = Array.isArray(value) ? value : fallback;
  const unique = new Set<string>();
  for (const item of source) {
    const assetId = normalizeAssetId(item);
    if (assetId !== null) unique.add(assetId);
    if (unique.size === VISUAL_SLIDESHOW_MAX_ASSETS) break;
  }
  return [...unique];
}

function visualAssetIdsForMode(
  mode: VisualBackgroundMode,
  assetIds: readonly string[],
): readonly string[] {
  if (mode === "color") return [];
  return mode === "image" ? assetIds.slice(0, 1) : assetIds;
}

function normalizeHexColor(value: unknown, fallback: string): string {
  return parseHexColor(value) ?? fallback;
}

function parseHexColor(value: unknown): string | undefined {
  return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value)
    ? value.toLowerCase()
    : undefined;
}

function normalizeAssetId(value: unknown): string | null {
  return typeof value === "string" && /^visual-[0-9a-f]{32}$/.test(value)
    ? value
    : null;
}

function normalizeInteger(
  value: unknown,
  fallback: number,
  minimum: number,
  maximum: number,
): number {
  return typeof value === "number" && Number.isSafeInteger(value)
    ? Math.max(minimum, Math.min(maximum, value))
    : fallback;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}
