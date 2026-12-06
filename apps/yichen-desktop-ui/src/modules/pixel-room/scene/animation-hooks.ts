import { useEffect, useState } from "react";
import { AnimationScheduler, clipFrames } from "./animation.js";
import type { AnimationClip, Direction } from "./types.js";

const scheduler = new AnimationScheduler();
let mountedClients = 0;

function visibilityChanged() {
  scheduler.setPaused(document.hidden);
}

function acquireVisibilityListener() {
  if (mountedClients++ === 0) {
    document.addEventListener("visibilitychange", visibilityChanged);
    visibilityChanged();
  }
  return () => {
    if (--mountedClients === 0) {
      document.removeEventListener("visibilitychange", visibilityChanged);
      scheduler.setPaused(false);
    }
  };
}

export function getAnimationDiagnostics() {
  return { ...scheduler.getDiagnostics(), mountedClients };
}

export interface ClipFrameOptions {
  enabled?: boolean | undefined;
  restartKey?: (string | number) | undefined;
  holdLast?: boolean | undefined;
  cycleDurationMs?: number | undefined;
  startedAt?: number | undefined;
}

export function useClipFrame(
  clip: AnimationClip | undefined,
  direction: Direction = "down",
  options: ClipFrameOptions = {},
) {
  const frames = clipFrames(clip, direction);
  const enabled = options.enabled !== false;
  const held = Boolean(
    enabled && options.holdLast && clip?.playback === "once",
  );
  const initial = held ? Math.max(0, frames.length - 1) : 0;
  const [state, setFrame] = useState({
    index: initial,
    restartKey: options.restartKey,
  });
  const frameMs = clip?.frameMs ?? 1_000;
  const playback = clip?.playback ?? "loop";

  useEffect(() => {
    const restartKey = options.restartKey;
    setFrame({ index: initial, restartKey });
    if (!enabled || held || frames.length < 2) return;
    const releaseVisibility = acquireVisibilityListener();
    const unsubscribe = scheduler.subscribe(
      frames.length,
      frameMs,
      playback,
      (index) => setFrame({ index, restartKey }),
      {
        cycleDurationMs: options.cycleDurationMs,
        startedAt: options.startedAt,
      },
    );
    return () => {
      unsubscribe();
      releaseVisibility();
    };
  }, [
    frames,
    enabled,
    held,
    initial,
    frameMs,
    playback,
    options.restartKey,
    options.cycleDurationMs,
    options.startedAt,
  ]);

  const index = state.restartKey === options.restartKey ? state.index : 0;
  const displayed = !enabled
    ? 0
    : held
      ? initial
      : Math.min(index, Math.max(0, frames.length - 1));
  return {
    index: displayed,
    image: frames[displayed],
    animated: enabled && !held && frames.length > 1,
  };
}
