import assert from "node:assert/strict";
import test from "node:test";

import {
  parseLyricsText,
  syncLyricsCues,
} from "../src/tools/music-tool/index.js";
import {
  createVideoOverlayController,
  normalizeVideoOverlayCues,
  normalizeVideoOverlaySettings,
  videoDanmakuCuesToTimedCues,
  videoOverlayCueVisibleAtDensity,
} from "../src/tools/video-tool/index.js";

const encode = (value: string) => new TextEncoder().encode(value);

test("music tool parses LRC lyrics and syncs cues by playback position", () => {
  const document = parseLyricsText(
    encode("[ti:Demo]\n[00:01.00]First\n[00:02.50]Second"),
    "demo.lrc",
  );
  assert.equal(document.metadata.ti, "Demo");
  assert.equal(syncLyricsCues(document.cues, 0), null);
  assert.equal(syncLyricsCues(document.cues, 1_000)?.text, "First");
  assert.equal(syncLyricsCues(document.cues, 2_500)?.text, "Second");
  assert.equal(syncLyricsCues(document.cues, 9_999)?.text, "Second");
});

test("music tool treats bounded subtitle cues as gapped lyrics", () => {
  const document = parseLyricsText(
    encode(
      "1\n00:00:01,000 --> 00:00:02,000\nLine one\n\n2\n00:00:03,000 --> 00:00:04,000\nLine two",
    ),
    "lyrics.srt",
  );
  assert.equal(syncLyricsCues(document.cues, 1_500)?.text, "Line one");
  assert.equal(syncLyricsCues(document.cues, 2_500), null);
  assert.equal(syncLyricsCues(document.cues, 3_500)?.text, "Line two");
});

test("video danmaku cues convert to bounded timed cues with defaults", () => {
  const cues = videoDanmakuCuesToTimedCues([
    { time_ms: 1_000, mode: "scroll", color: "#FF0000", text: "hi" },
    { time_ms: 2_000, mode: "top", color: null, text: "top" },
    { time_ms: 3_000, mode: "bottom", color: "#00FF00", text: "bottom" },
  ]);
  assert.deepEqual(
    cues.map((cue) => ({
      start_ms: cue.start_ms,
      end_ms: cue.end_ms,
      mode: cue.mode,
      color: cue.color,
    })),
    [
      { start_ms: 1_000, end_ms: 5_000, mode: "scroll", color: "#FF0000" },
      { start_ms: 2_000, end_ms: 7_000, mode: "top", color: null },
      { start_ms: 3_000, end_ms: 8_000, mode: "bottom", color: "#00FF00" },
    ],
  );
});

test("video overlay settings clamp controls deterministically", () => {
  assert.deepEqual(
    normalizeVideoOverlaySettings({
      densityPercent: 0,
      direction: "left_to_right",
      regionPercent: 200,
      opacityPercent: 55,
    }),
    {
      densityPercent: 10,
      direction: "left_to_right",
      regionPercent: 100,
      opacityPercent: 55,
    },
  );
  assert.equal(videoOverlayCueVisibleAtDensity(0, 40), true);
  assert.equal(videoOverlayCueVisibleAtDensity(1, 40), false);
  assert.equal(videoOverlayCueVisibleAtDensity(3, 40), true);
});

test("video overlay orders cues before its forward-only timeline cursor", () => {
  const cues = videoDanmakuCuesToTimedCues([
    { time_ms: 10_000, mode: "scroll", color: null, text: "future" },
    { time_ms: 1_000, mode: "scroll", color: null, text: "current" },
  ]);

  assert.deepEqual(
    normalizeVideoOverlayCues(cues).map((cue) => cue.text),
    ["current", "future"],
  );
});

test("video overlay wakes when playback starts and resumes", () => {
  const frames: FrameRequestCallback[] = [];
  const painted: string[] = [];
  let playing = false;
  let positionMs = 1_000;
  const playback = { listener: null as (() => void) | null };
  let unsubscribed = false;
  const originalRequestAnimationFrame = globalThis.requestAnimationFrame;
  const originalCancelAnimationFrame = globalThis.cancelAnimationFrame;
  const originalDevicePixelRatio = globalThis.devicePixelRatio;
  globalThis.requestAnimationFrame = (callback) => {
    frames.push(callback);
    return frames.length;
  };
  globalThis.cancelAnimationFrame = () => undefined;
  Object.defineProperty(globalThis, "devicePixelRatio", {
    configurable: true,
    value: 1,
  });
  const context = {
    clearRect: () => undefined,
    fillText: (text: string) => painted.push(text),
    measureText: (text: string) => ({ width: text.length * 10 }),
    fillStyle: "",
    font: "",
    globalAlpha: 1,
    shadowBlur: 0,
    shadowColor: "",
  } as unknown as CanvasRenderingContext2D;
  const canvas = {
    width: 0,
    height: 0,
    getContext: () => context,
    getBoundingClientRect: () => ({ width: 960, height: 540 }),
  } as unknown as HTMLCanvasElement;

  try {
    const overlay = createVideoOverlayController(
      canvas,
      () => positionMs,
      () => playing,
      (listener) => {
        playback.listener = listener;
        return () => {
          unsubscribed = true;
        };
      },
    );
    overlay.setCues(
      videoDanmakuCuesToTimedCues([
        { time_ms: 10_000, mode: "scroll", color: null, text: "future" },
        { time_ms: 1_000, mode: "scroll", color: null, text: "current" },
      ]),
    );
    assert.equal(frames.length, 0);

    playing = true;
    playback.listener?.();
    frames.shift()?.(0);
    assert.ok(painted.includes("current"));

    playing = false;
    frames.shift()?.(16);
    assert.equal(frames.length, 0);
    positionMs = 10_000;
    playing = true;
    playback.listener?.();
    frames.shift()?.(32);
    assert.ok(painted.includes("future"));

    overlay.dispose();
    assert.equal(unsubscribed, true);
  } finally {
    globalThis.requestAnimationFrame = originalRequestAnimationFrame;
    globalThis.cancelAnimationFrame = originalCancelAnimationFrame;
    Object.defineProperty(globalThis, "devicePixelRatio", {
      configurable: true,
      value: originalDevicePixelRatio,
    });
  }
});
