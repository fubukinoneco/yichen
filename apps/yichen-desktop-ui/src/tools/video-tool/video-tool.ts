import { createElement, useEffect, useRef, type ReactElement } from "react";

import {
  createMediaPlayerForElement,
  type MediaPlayerCreateOptions,
  type MediaPlayerHandle,
} from "../media-player/index.js";
import { parseTimedText, type TimedTextDocument } from "../timed-text/index.js";
import {
  createVideoOverlayController,
  type VideoOverlayHandle,
} from "./video-overlay.js";

export type VideoToolHandle = Readonly<{
  media: MediaPlayerHandle;
  overlay: VideoOverlayHandle;
  parseTimedText(
    bytes: Uint8Array,
    sourceName: string,
    format:
      | "lrc"
      | "srt"
      | "vtt"
      | "ass"
      | "ssa"
      | "bilibili_xml"
      | "dplayer_json"
      | null,
  ): TimedTextDocument;
}>;

export type VideoToolSurfaceProps = Readonly<{
  ariaLabel: string;
  className?: string;
  options?: MediaPlayerCreateOptions;
  onHandleChange: (handle: VideoToolHandle | null) => void;
}>;

/**
 * Tool-owned video surface: one media element plus one timed-cue overlay
 * canvas. Components receive only the bounded handle and never touch the DOM.
 */
export function VideoToolSurface({
  ariaLabel,
  className,
  options,
  onHandleChange,
}: VideoToolSurfaceProps): ReactElement {
  const videoRef = useRef<HTMLVideoElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const video = videoRef.current;
    const canvas = canvasRef.current;
    if (video === null || canvas === null) return;
    const media = createMediaPlayerForElement(video, options);
    const overlay = createVideoOverlayController(
      canvas,
      () => media.currentTime * 1_000,
      () => media.snapshot().status === "playing",
      (listener) => media.subscribe(() => listener()),
    );
    const handle: VideoToolHandle = Object.freeze({
      media,
      overlay,
      parseTimedText: (bytes, sourceName, format) =>
        parseTimedText({ bytes, source_name: sourceName, format }),
    });
    onHandleChange(handle);
    return () => {
      onHandleChange(null);
      overlay.dispose();
      media.dispose();
    };
  }, [onHandleChange, options]);

  return createElement(
    "div",
    { className: "yichen-video-tool__stage" },
    createElement("video", {
      "aria-label": ariaLabel,
      className,
      controls: false,
      playsInline: true,
      ref: videoRef,
    }),
    createElement("canvas", {
      className: "yichen-video-tool__overlay",
      "aria-hidden": "true",
      ref: canvasRef,
    }),
  );
}
