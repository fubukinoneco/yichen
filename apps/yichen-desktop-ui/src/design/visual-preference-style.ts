import { type CSSProperties, useMemo } from "react";

import { visualImageAssetUrl } from "../platform/visual-image-assets.js";
import { conversationBubbleTextColor, resolveConversationBubbleColors } from "./color-themes.js";
import {
  defaultGlobalVisualSurfaces,
  resolveDisplayVisualSurfaces,
  type ConversationBubbleRole,
  type VisualBackgroundAppearance,
  type VisualPreferences,
  type VisualSurfaceId,
  visualSurfaceIds,
} from "./visual-preferences.js";
import {
  activeVisualAssetId,
  useVisualSlideshowClock,
} from "./visual-slideshow.js";

type VisualCssVariables = CSSProperties &
  Partial<
    Record<
      | `--visual-${VisualSurfaceId}-${"color" | "image" | "image-opacity" | "text"}`
      | `--visual-${ConversationBubbleRole}Bubble-${"color" | "text"}`,
      string
    >
  >;

export function useVisualPreferenceStyle(
  preferences: VisualPreferences | null,
  personId: string | null,
): VisualCssVariables {
  const surfaces = useMemo(
    () =>
      preferences === null ? null : resolveDisplayVisualSurfaces(preferences),
    [preferences],
  );
  const clockAppearances = useMemo(
    () => (surfaces === null ? [] : [surfaces.desktop]),
    [surfaces],
  );
  const nowUnixMs = useVisualSlideshowClock(
    clockAppearances,
    preferences?.reduceMotion !== true,
  );

  return useMemo(() => {
    if (surfaces === null || preferences === null) return {};
    const style: VisualCssVariables = {};
    for (const surfaceId of visualSurfaceIds) {
      const surface = surfaces[surfaceId];
      style[`--visual-${surfaceId}-color`] =
        surfaceId === "desktop"
          ? backgroundColorValue(
              surfaces.desktop,
              defaultGlobalVisualSurfaces.desktop.color,
            )
          : surface.color;
      style[`--visual-${surfaceId}-text`] = surface.textColor;
      style[`--visual-${surfaceId}-image`] = "none";
      style[`--visual-${surfaceId}-image-opacity`] = "0";
    }
    const { assistant, user } = resolveConversationBubbleColors(preferences, surfaces.systemSubpage);
    style["--visual-assistantBubble-color"] = assistant;
    style["--visual-assistantBubble-text"] = conversationBubbleTextColor(assistant);
    style["--visual-userBubble-color"] = user;
    style["--visual-userBubble-text"] = conversationBubbleTextColor(user);
    const activeAssetId = activeVisualAssetId(
      surfaces.desktop,
      `global:${personId ?? "signed-out"}:desktop`,
      nowUnixMs,
    );
    style["--visual-desktop-image"] = backgroundImageValue(
      surfaces.desktop,
      activeAssetId === null ? null : visualImageAssetUrl(activeAssetId),
    );
    style["--visual-desktop-image-opacity"] =
      activeAssetId === null ? "0" : String(surfaces.desktop.imageOpacity);
    return style;
  }, [nowUnixMs, personId, preferences, surfaces]);
}

export function backgroundImageValue(
  appearance: VisualBackgroundAppearance,
  imageUrl: string | null,
): string {
  if (appearance.mode === "color" || imageUrl === null) return "none";
  const escapedUrl = imageUrl.replaceAll('"', "%22");
  return `url("${escapedUrl}")`;
}

export function backgroundColorValue(
  appearance: VisualBackgroundAppearance,
  systemDefaultColor: string,
): string {
  return appearance.mode === "color" ? appearance.color : systemDefaultColor;
}
