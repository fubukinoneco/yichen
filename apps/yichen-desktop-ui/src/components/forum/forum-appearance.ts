import { type CSSProperties, useEffect, useMemo, useState } from "react";

import {
  normalizeVisualSurfaceAppearance,
  type VisualBackgroundAppearance,
} from "../../design/visual-preferences.js";
import {
  activeVisualAssetId,
  useVisualSlideshowClock,
} from "../../design/visual-slideshow.js";
import {
  type VisualImageAssetOwner,
  visualImageAssetUrl,
} from "../../platform/visual-image-assets.js";

const FORUM_APPEARANCE_VERSION = 1;
const FORUM_APPEARANCE_EVENT = "yichen:forum-appearance-changed";

export type ForumAppearance = Readonly<{
  version: 1;
  background: VisualBackgroundAppearance;
}>;

export const defaultForumAppearance: ForumAppearance = {
  version: FORUM_APPEARANCE_VERSION,
  background: {
    mode: "color",
    color: "#f5f7f8",
    textColor: "#223038",
    imageOpacity: 0.32,
    slideshow: {
      assetIds: [],
      intervalSeconds: 300,
      order: "sequential",
    },
  },
};

export function forumAppearanceOwnerId(
  personId: string,
  workspaceId: string,
): string {
  return `forum:${personId}:${workspaceId}`;
}

export function forumAppearanceAssetOwner(
  personId: string,
  workspaceId: string,
): VisualImageAssetOwner {
  return {
    kind: "instance",
    id: forumAppearanceOwnerId(personId, workspaceId),
  };
}

export const forumAppearanceStorage = {
  load(personId: string, workspaceId: string): ForumAppearance {
    const key = storageKey(personId, workspaceId);
    try {
      const value = globalThis.localStorage?.getItem(key);
      return value === null
        ? defaultForumAppearance
        : normalizeForumAppearance(JSON.parse(value));
    } catch {
      return defaultForumAppearance;
    }
  },

  save(
    personId: string,
    workspaceId: string,
    appearance: ForumAppearance,
  ): void {
    const normalized = normalizeForumAppearance(appearance);
    globalThis.localStorage?.setItem(
      storageKey(personId, workspaceId),
      JSON.stringify(normalized),
    );
    globalThis.dispatchEvent?.(
      new CustomEvent(FORUM_APPEARANCE_EVENT, {
        detail: { personId, workspaceId },
      }),
    );
  },
};

export function useForumAppearance(
  personId: string,
  workspaceId: string,
): ForumAppearance {
  const [appearance, setAppearance] = useState(() =>
    forumAppearanceStorage.load(personId, workspaceId),
  );
  useEffect(() => {
    setAppearance(forumAppearanceStorage.load(personId, workspaceId));
    const refresh = (event: Event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (
        typeof detail !== "object" ||
        detail === null ||
        (detail as { personId?: unknown }).personId !== personId ||
        (detail as { workspaceId?: unknown }).workspaceId !== workspaceId
      ) {
        return;
      }
      setAppearance(forumAppearanceStorage.load(personId, workspaceId));
    };
    globalThis.addEventListener?.(FORUM_APPEARANCE_EVENT, refresh);
    return () =>
      globalThis.removeEventListener?.(FORUM_APPEARANCE_EVENT, refresh);
  }, [personId, workspaceId]);
  return appearance;
}

type ForumSurfaceStyle = CSSProperties &
  Readonly<{
    "--forum-background-color": string;
    "--forum-background-image": string;
    "--forum-background-image-opacity": string;
    "--forum-text-color": string;
  }>;

export function useForumAppearanceStyle(
  personId: string,
  workspaceId: string,
): ForumSurfaceStyle {
  const appearance = useForumAppearance(personId, workspaceId);
  const clockAppearances = useMemo(
    () => [appearance.background],
    [appearance.background],
  );
  const nowUnixMs = useVisualSlideshowClock(clockAppearances, true);
  return useMemo(() => {
    const activeAssetId = activeVisualAssetId(
      appearance.background,
      `forum:${personId}:${workspaceId}`,
      nowUnixMs,
    );
    const imageUrl =
      activeAssetId === null ? null : visualImageAssetUrl(activeAssetId);
    return {
      "--forum-background-color": appearance.background.color,
      "--forum-background-image":
        imageUrl === null
          ? "none"
          : `url("${imageUrl.replaceAll('"', "%22")}")`,
      "--forum-background-image-opacity":
        imageUrl === null ? "0" : String(appearance.background.imageOpacity),
      "--forum-text-color": appearance.background.textColor,
    };
  }, [appearance.background, nowUnixMs, personId, workspaceId]);
}

function storageKey(personId: string, workspaceId: string): string {
  return `yichen:forum-appearance:v${FORUM_APPEARANCE_VERSION}:${personId}:${workspaceId}`;
}

export function normalizeForumAppearance(value: unknown): ForumAppearance {
  const source =
    typeof value === "object" && value !== null
      ? (value as Record<string, unknown>)
      : {};
  return {
    version: FORUM_APPEARANCE_VERSION,
    background: normalizeVisualSurfaceAppearance(
      source.background,
      defaultForumAppearance.background,
    ),
  };
}
