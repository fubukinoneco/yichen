import {
  createVideoOverlayController,
  normalizeVideoOverlaySettings,
  VIDEO_OVERLAY_DEFAULT_SETTINGS,
  type VideoOverlayHandle,
  type VideoOverlaySettings,
} from "./video-overlay.js";
import type { MediaPort } from "../media-player/persistent-media-player.js";
import type { TimedTrackTimeline } from "../timed-text/timed-track-timeline.js";

export interface MultimediaOverlayOptions {
  canvas?: HTMLCanvasElement;
  document?: Document;
  settings?: VideoOverlaySettings;
}
export interface MultimediaOverlay {
  attach(target: HTMLElement | null, visible: boolean): void;
  setSettings(settings: VideoOverlaySettings): void;
  dispose(): void;
}

/** Owns only presentation. Hiding or detaching never pauses the media owner. */
export function createMultimediaOverlay(
  media: MediaPort,
  timeline: TimedTrackTimeline,
  options: MultimediaOverlayOptions = {},
): MultimediaOverlay {
  const canvas = options.canvas ?? (options.document ?? globalThis.document)?.createElement("canvas");
  if (canvas === undefined) throw new Error("multimedia.overlay_environment_unavailable");
  let settings = normalizeVideoOverlaySettings(options.settings ?? VIDEO_OVERLAY_DEFAULT_SETTINGS);
  let target: HTMLElement | null = null;
  let visible = false;
  let disposed = false;
  let renderer: VideoOverlayHandle | null = null;
  let renderedPlaying: boolean | null = null;
  let renderedPosition: number | null = null;
  let cues = timeline.presentationCues();
  const context = canvas.getContext("2d");
  canvas.setAttribute("aria-hidden", "true");
  canvas.style.position = "absolute";
  canvas.style.inset = "0";
  canvas.style.width = "100%";
  canvas.style.height = "100%";
  canvas.style.pointerEvents = "none";
  canvas.style.display = "none";

  const playing = (): boolean => media.snapshot().status === "playing";
  const position = (): number => media.snapshot().currentTime * 1000;
  const canPresent = (): boolean => !disposed && target !== null && visible && cues.length > 0 && context !== null &&
    !["idle", "loading", "error", "disposed"].includes(media.snapshot().status);
  const releaseRenderer = (): void => {
    renderer?.dispose();
    renderer = null;
    renderedPlaying = null;
    renderedPosition = null;
  };

  function refresh(cuesChanged = false): void {
    if (disposed) return;
    if (!canPresent()) {
      releaseRenderer();
      context?.clearRect(0, 0, canvas.width, canvas.height);
      return;
    }
    const nowPlaying = playing();
    const nowPosition = position();
    // The existing drawing engine is retained; recreating cancels its pending RAF immediately.
    if (renderer !== null && renderedPlaying !== nowPlaying) releaseRenderer();
    if (renderer === null) {
      renderer = createVideoOverlayController(canvas, position, () => canPresent() && playing());
      renderedPlaying = nowPlaying;
      renderer.setSettings(settings);
      renderer.setCues(cues);
      renderedPosition = nowPosition;
      return;
    }
    if (cuesChanged || (!nowPlaying && renderedPosition !== nowPosition)) {
      renderer.setCues(cues);
      renderedPosition = nowPosition;
    }
  }

  const unsubscribeMedia = media.subscribe(() => refresh());
  const unsubscribeTimeline = timeline.subscribe(() => {
    if (disposed) return;
    cues = timeline.snapshot().length === 0 ? [] : timeline.presentationCues();
    refresh(true);
  });

  return Object.freeze({
    attach(nextTarget: HTMLElement | null, nextVisible: boolean): void {
      if (disposed) throw new Error("multimedia.overlay_disposed");
      const changedTarget = target !== nextTarget;
      target = nextTarget;
      visible = nextVisible;
      if (changedTarget) releaseRenderer();
      if (target === null) canvas.remove();
      else if (canvas.parentNode !== target) target.appendChild(canvas);
      canvas.style.display = target !== null && visible ? "block" : "none";
      refresh();
    },
    setSettings(next: VideoOverlaySettings): void {
      if (disposed) throw new Error("multimedia.overlay_disposed");
      settings = normalizeVideoOverlaySettings(next);
      if (renderer !== null) renderer.setSettings(settings);
      else refresh();
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      releaseRenderer();
      unsubscribeMedia();
      unsubscribeTimeline();
      canvas.remove();
      target = null;
      cues = [];
    },
  });
}

export type { VideoOverlaySettings } from "./video-overlay.js";
