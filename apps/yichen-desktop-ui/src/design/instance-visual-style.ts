import { type CSSProperties, useEffect, useMemo, useState } from "react";

import { visualImageAssetUrl } from "../platform/visual-image-assets.js";
import type { DesktopWindowRecord } from "../windows/window-state.js";
import {
  browserVisualPreferencesStorage,
  defaultInstanceVisualPreferences,
  INSTANCE_VISUAL_CHANGE_EVENT,
  type InstanceVisualChangeDetail,
  instanceVisualOwnerRef,
  instanceVisualPreferencesStorage,
  migrateBrowserVisualPreferences,
} from "./instance-visual-preferences.js";
import {
  backgroundColorValue,
  backgroundImageValue,
} from "./visual-preference-style.js";
import type { VisualBackgroundAppearance } from "./visual-preferences.js";
import {
  activeVisualAssetId,
  useVisualSlideshowClock,
} from "./visual-slideshow.js";

export const AI_VISUAL_OWNER_REF = instanceVisualOwnerRef(
  "module",
  "system.ai_floating",
);

const browserVisualMigrationKeys = new Set<string>();

type WindowVisualOwner = Readonly<{
  windowId: string;
  richOwnerRef: string | null;
  browserOwnerRef: string | null;
}>;

type InstanceSurfaceStyle = CSSProperties &
  Partial<
    Record<
      | "--instance-visual-color"
      | "--instance-visual-image"
      | "--instance-visual-image-opacity"
      | "--instance-visual-text",
      string
    >
  >;

export type InstanceWindowVisualStyle = Readonly<{
  frame: CSSProperties;
  surface: CSSProperties;
  scope: "browser" | "instance" | "system";
  opacityPercent: number;
}>;

export function useInstanceOwnerViewportStyle(
  personId: string | null,
  ownerRef: string,
): InstanceWindowVisualStyle {
  const revision = useInstanceVisualRevision(personId, [ownerRef]);
  const preferences = useMemo(() => {
    void revision;
    return personId === null
      ? null
      : instanceVisualPreferencesStorage.load(personId, ownerRef);
  }, [ownerRef, personId, revision]);
  const clockAppearances = useMemo(
    () => (preferences === null ? [] : [preferences.viewport]),
    [preferences],
  );
  const nowUnixMs = useVisualSlideshowClock(clockAppearances);

  return useMemo(() => {
    if (personId === null || preferences === null) {
      return {
        frame: {},
        surface: {},
        scope: "system",
        opacityPercent: 100,
      };
    }
    return {
      frame: { opacity: preferences.windowOpacity },
      surface: visualSurfaceStyle(
        preferences.viewport,
        defaultInstanceVisualPreferences.viewport,
        `instance:${personId}:${ownerRef}:viewport`,
        nowUnixMs,
      ),
      scope: "instance",
      opacityPercent: Math.round(preferences.windowOpacity * 100),
    };
  }, [nowUnixMs, ownerRef, personId, preferences]);
}

export function useInstanceSubpageStyle(
  personId: string | null,
  ownerRef: string | null,
): CSSProperties {
  const revision = useInstanceVisualRevision(personId, [ownerRef]);
  const appearance = useMemo(() => {
    void revision;
    return personId === null || ownerRef === null
      ? null
      : instanceVisualPreferencesStorage.load(personId, ownerRef).subpage;
  }, [ownerRef, personId, revision]);
  const clockAppearances = useMemo(
    () => (appearance === null ? [] : [appearance]),
    [appearance],
  );
  const nowUnixMs = useVisualSlideshowClock(clockAppearances);

  return useMemo(() => {
    if (appearance === null || personId === null || ownerRef === null)
      return {};
    return visualSurfaceStyle(
      appearance,
      defaultInstanceVisualPreferences.subpage,
      `instance:${personId}:${ownerRef}:subpage`,
      nowUnixMs,
    );
  }, [appearance, nowUnixMs, ownerRef, personId]);
}

export function useInstanceWindowStyles(
  personId: string | null,
  windows: ReadonlyArray<DesktopWindowRecord>,
): Readonly<Record<string, InstanceWindowVisualStyle>> {
  const ownerEntriesKey = JSON.stringify(windows.map((window): WindowVisualOwner => ({
    windowId: window.id,
    richOwnerRef: instanceOwnerRefForWindow(window),
    browserOwnerRef: window.kind === "browser"
      ? instanceVisualOwnerRef("browser", window.contextRef)
      : null,
  })));
  // Window arrays and geometry can change while the appearance owners remain the same.
  const ownerEntries = useMemo(
    () => JSON.parse(ownerEntriesKey) as readonly WindowVisualOwner[],
    [ownerEntriesKey],
  );
  const ownerRefs = useMemo(
    () =>
      ownerEntries.flatMap((entry) =>
        [entry.richOwnerRef, entry.browserOwnerRef].filter(
          (ownerRef): ownerRef is string => ownerRef !== null,
        ),
      ),
    [ownerEntries],
  );
  const revision = useInstanceVisualRevision(personId, ownerRefs);

  useEffect(() => {
    if (personId === null) return;
    for (const entry of ownerEntries) {
      if (entry.browserOwnerRef === null) continue;
      const migrationKey = `${personId}:${entry.browserOwnerRef}`;
      if (browserVisualMigrationKeys.has(migrationKey)) continue;
      browserVisualMigrationKeys.add(migrationKey);
      const browserInstanceId = entry.browserOwnerRef.slice("browser:".length);
      void migrateBrowserVisualPreferences(personId, browserInstanceId).catch(
        () => browserVisualMigrationKeys.delete(migrationKey),
      );
    }
  }, [ownerEntries, personId]);

  const richPreferences = useMemo(() => {
    void revision;
    if (personId === null)
      return new Map<
        string,
        ReturnType<typeof instanceVisualPreferencesStorage.load>
      >();
    return new Map(
      ownerEntries.flatMap((entry) =>
        entry.richOwnerRef === null
          ? []
          : [
              [
                entry.richOwnerRef,
                instanceVisualPreferencesStorage.load(
                  personId,
                  entry.richOwnerRef,
                ),
              ] as const,
            ],
      ),
    );
  }, [ownerEntries, personId, revision]);
  const browserPreferences = useMemo(() => {
    void revision;
    if (personId === null)
      return new Map<
        string,
        ReturnType<typeof browserVisualPreferencesStorage.load>
      >();
    return new Map(
      ownerEntries.flatMap((entry) =>
        entry.browserOwnerRef === null
          ? []
          : [
              [
                entry.browserOwnerRef,
                browserVisualPreferencesStorage.load(
                  personId,
                  entry.browserOwnerRef,
                ),
              ] as const,
            ],
      ),
    );
  }, [ownerEntries, personId, revision]);
  const appearances = useMemo(
    () =>
      [...richPreferences.values()].map((preferences) => preferences.viewport),
    [richPreferences],
  );
  const nowUnixMs = useVisualSlideshowClock(appearances);

  return useMemo(() => {
    const styles: Record<string, InstanceWindowVisualStyle> = {};
    for (const entry of ownerEntries) {
      if (personId !== null && entry.richOwnerRef !== null) {
        const preferences = richPreferences.get(entry.richOwnerRef);
        if (preferences !== undefined) {
          styles[entry.windowId] = {
            frame: { opacity: preferences.windowOpacity },
            surface: visualSurfaceStyle(
              preferences.viewport,
              defaultInstanceVisualPreferences.viewport,
              `instance:${personId}:${entry.richOwnerRef}:viewport`,
              nowUnixMs,
            ),
            scope: "instance",
            opacityPercent: Math.round(preferences.windowOpacity * 100),
          };
          continue;
        }
      }
      if (personId !== null && entry.browserOwnerRef !== null) {
        const preferences = browserPreferences.get(entry.browserOwnerRef);
        if (preferences !== undefined) {
          styles[entry.windowId] = {
            frame: { opacity: preferences.windowOpacity },
            surface: {},
            scope: "browser",
            opacityPercent: Math.round(preferences.windowOpacity * 100),
          };
          continue;
        }
      }
      styles[entry.windowId] = {
        frame: {},
        surface: {},
        scope: "system",
        opacityPercent: 100,
      };
    }
    return styles;
  }, [browserPreferences, nowUnixMs, ownerEntries, personId, richPreferences]);
}

export function ownerRefForWindow(window: DesktopWindowRecord): string | null {
  return instanceOwnerRefForWindow(window);
}

/** Returns null for system-owned windows that use the unified system style. */
export function instanceOwnerRefForWindow(
  window: DesktopWindowRecord,
): string | null {
  if (window.kind === "component_view") {
    return instanceVisualOwnerRef("component", window.instanceId);
  }
  if (window.kind === "ai_conversation") return AI_VISUAL_OWNER_REF;
  if (window.kind === "fixed_module" && window.contextRef === "system.notebook" && window.moduleInstance !== undefined) {
    return instanceVisualOwnerRef("module", `${window.contextRef}:${window.moduleInstance.instanceId}`);
  }
  return null;
}

function useInstanceVisualRevision(
  personId: string | null,
  ownerRefs: readonly (string | null)[],
): number {
  const [revision, setRevision] = useState(0);
  const ownerKey = ownerRefs.join("\u0000");
  useEffect(() => {
    const observedOwnerRefs =
      ownerKey.length === 0 ? [] : ownerKey.split("\u0000");
    const listener = (event: Event) => {
      const detail = (event as CustomEvent<InstanceVisualChangeDetail>).detail;
      if (
        detail?.personId === personId &&
        observedOwnerRefs.some((ownerRef) => ownerRef === detail.ownerRef)
      ) {
        setRevision((current) => current + 1);
      }
    };
    globalThis.addEventListener?.(INSTANCE_VISUAL_CHANGE_EVENT, listener);
    return () =>
      globalThis.removeEventListener?.(INSTANCE_VISUAL_CHANGE_EVENT, listener);
  }, [ownerKey, personId]);
  return revision;
}

function visualSurfaceStyle(
  appearance: VisualBackgroundAppearance,
  fallback: VisualBackgroundAppearance,
  seed: string,
  nowUnixMs: number,
): InstanceSurfaceStyle {
  const assetId = activeVisualAssetId(appearance, seed, nowUnixMs);
  const image = backgroundImageValue(
    appearance,
    assetId === null ? null : visualImageAssetUrl(assetId),
  );
  const followsTheme = appearance.mode === "color" &&
    appearance.color === fallback.color && appearance.textColor === fallback.textColor;
  const text = followsTheme
    ? `var(--visual-systemSubpage-text, ${fallback.textColor})`
    : appearance.textColor;
  return {
    "--instance-visual-color": followsTheme
      ? `var(--visual-systemSubpage-color, ${fallback.color})`
      : backgroundColorValue(appearance, fallback.color),
    "--instance-visual-image": image,
    "--instance-visual-image-opacity":
      image === "none" ? "0" : String(appearance.imageOpacity),
    "--instance-visual-text": text,
    color: text,
  };
}
