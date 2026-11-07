import { useEffect, useMemo, useState } from "react";

import type { VisualBackgroundAppearance } from "./visual-preferences.js";

export function activeVisualAssetId(
  appearance: VisualBackgroundAppearance,
  seed: string,
  nowUnixMs: number,
): string | null {
  const assets = appearance.slideshow.assetIds;
  if (appearance.mode === "color" || assets.length === 0) return null;
  if (appearance.mode === "image") return assets[0] ?? null;
  if (assets.length === 1) return assets[0] ?? null;
  const intervalMs = appearance.slideshow.intervalSeconds * 1_000;
  const step = Math.floor(Math.max(0, nowUnixMs) / intervalMs);
  if (appearance.slideshow.order === "sequential") {
    return assets[step % assets.length] ?? null;
  }
  const cycle = Math.floor(step / assets.length);
  const position = step % assets.length;
  return shuffledAssets(assets, `${seed}:${cycle}`)[position] ?? null;
}

export function slideshowNextBoundaryDelay(
  appearances: readonly VisualBackgroundAppearance[],
  nowUnixMs: number,
): number | null {
  const intervals = appearances.flatMap((appearance) =>
    appearance.mode === "slideshow" && appearance.slideshow.assetIds.length > 1
      ? [appearance.slideshow.intervalSeconds * 1_000]
      : [],
  );
  if (intervals.length === 0) return null;
  return Math.min(
    ...intervals.map((interval) => {
      const elapsed = Math.max(0, nowUnixMs) % interval;
      return Math.max(1, interval - elapsed);
    }),
  );
}

export function useVisualSlideshowClock(
  appearances: readonly VisualBackgroundAppearance[],
  enabled = true,
): number {
  const intervalKey = useMemo(
    () =>
      appearances
        .flatMap((appearance) =>
          appearance.mode === "slideshow" &&
          appearance.slideshow.assetIds.length > 1
            ? [appearance.slideshow.intervalSeconds]
            : [],
        )
        .sort((left, right) => left - right)
        .join(","),
    [appearances],
  );
  const [nowUnixMs, setNowUnixMs] = useState(() => Date.now());

  useEffect(() => {
    if (!enabled || intervalKey.length === 0) return;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      const now = Date.now();
      const delay = slideshowNextBoundaryDelay(appearances, now);
      if (delay === null) return;
      timeout = setTimeout(() => {
        setNowUnixMs(Date.now());
        schedule();
      }, delay + 20);
    };
    setNowUnixMs(Date.now());
    schedule();
    return () => clearTimeout(timeout);
  }, [appearances, enabled, intervalKey]);

  return enabled ? nowUnixMs : 0;
}

function shuffledAssets(
  assets: readonly string[],
  seed: string,
): readonly string[] {
  const shuffled = [...assets];
  let state = hashSeed(seed);
  for (let index = shuffled.length - 1; index > 0; index -= 1) {
    state = xorshift32(state);
    const target = state % (index + 1);
    [shuffled[index], shuffled[target]] = [
      shuffled[target] as string,
      shuffled[index] as string,
    ];
  }
  return shuffled;
}

function hashSeed(value: string): number {
  let hash = 2_166_136_261;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 16_777_619);
  }
  return hash === 0 ? 0x9e37_79b9 : hash >>> 0;
}

function xorshift32(value: number): number {
  let next = value >>> 0;
  next ^= next << 13;
  next ^= next >>> 17;
  next ^= next << 5;
  return next >>> 0;
}
