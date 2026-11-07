import type { MediaPlayerHandle } from "../tools/media-player/index.js";
import type { VideoToolHandle } from "../tools/video-tool/index.js";
import {
  assertComponentStandardToolFeature,
  assertComponentStandardToolFeatures,
  type ComponentStandardToolAuthorization,
} from "./component-standard-tool-authority.js";

/** Keeps every media side effect behind the exact slices bound to the renderer. */
export function authorizeComponentMediaPlayerHandle(
  handle: MediaPlayerHandle,
  authorization: ComponentStandardToolAuthorization,
  domain: "media" | "music" | "video" = "media",
): MediaPlayerHandle {
  const requireControl = (slice: string) =>
    assertComponentStandardToolFeature(
      authorization,
      domain === "media" ? `media.${slice}` : `${domain}.playback`,
    );
  const requireEvents = () =>
    requireControl("events");
  return Object.freeze({
    ...(handle.presentation === undefined ? {} : { presentation: Object.freeze({
      snapshot: () => { requireEvents(); return handle.presentation!.snapshot(); },
      subscribe: (listener: Parameters<NonNullable<MediaPlayerHandle["presentation"]>["subscribe"]>[0]) => {
        requireEvents();
        return handle.presentation!.subscribe(state => {
          try { requireEvents(); } catch { return; }
          listener(state);
        });
      },
      request: () => {
        requireControl("playback");
        if (domain === "media") assertComponentStandardToolFeature(authorization, "media.video");
        return handle.presentation!.request();
      },
      exit: () => { requireControl("playback"); return handle.presentation!.exit(); },
    }) }),
    get currentTime() {
      requireEvents();
      return handle.currentTime;
    },
    get duration() {
      requireEvents();
      return handle.duration;
    },
    get ended() {
      requireEvents();
      return handle.ended;
    },
    get error() {
      requireEvents();
      return handle.error;
    },
    load: (source, options) => {
      if (domain === "media") {
        const mediaSlice = source.mimeType.startsWith("video/")
          ? "media.video"
          : "media.audio";
        const sourceSlice =
          source.kind === "reference"
            ? "media.source.reference"
            : "media.source.bytes";
        assertComponentStandardToolFeatures(authorization, [
          mediaSlice,
          sourceSlice,
        ]);
      } else {
        requireControl("playback");
      }
      return handle.load(source, options);
    },
    play: () => {
      requireControl("playback");
      return handle.play();
    },
    pause: () => {
      requireControl("playback");
      handle.pause();
    },
    seek: (seconds) => {
      requireControl("seek");
      handle.seek(seconds);
    },
    setVolume: (volume) => {
      requireControl("volume");
      handle.setVolume(volume);
    },
    setMuted: (muted) => {
      requireControl("volume");
      handle.setMuted(muted);
    },
    snapshot: () => {
      requireEvents();
      return handle.snapshot();
    },
    subscribe: (listener) => {
      requireEvents();
      return handle.subscribe(listener);
    },
    dispose: () => {
      requireControl("lifecycle");
      handle.dispose();
    },
  });
}

export function authorizeComponentVideoToolHandle(
  handle: VideoToolHandle,
  authorization: ComponentStandardToolAuthorization,
  parseTimedText: VideoToolHandle["parseTimedText"],
): VideoToolHandle {
  const requireOverlay = () => {
    if (!authorization.hasFeatureSlice("video.subtitle.overlay") &&
        !authorization.hasFeatureSlice("video.danmaku.overlay")) {
      assertComponentStandardToolFeature(authorization, "video.subtitle.overlay");
    }
  };
  return Object.freeze<VideoToolHandle>({
    media: authorizeComponentMediaPlayerHandle(handle.media, authorization, "video"),
    parseTimedText,
    overlay: Object.freeze<VideoToolHandle["overlay"]>({
      setCues: cues => {
        requireOverlay();
        for (const cue of cues) {
          assertComponentStandardToolFeature(authorization,
            cue.mode === "subtitle" ? "video.subtitle.overlay" : "video.danmaku.overlay");
        }
        handle.overlay.setCues(cues);
      },
      setSettings: settings => {
        requireOverlay();
        handle.overlay.setSettings(settings);
      },
      setVisible: visible => { requireOverlay(); handle.overlay.setVisible(visible); },
      clear: () => { requireOverlay(); handle.overlay.clear(); },
      dispose: () => { requireOverlay(); handle.overlay.dispose(); },
    }),
  });
}
