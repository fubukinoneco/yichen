import type { TimedTextCue } from "../timed-text/index.js";

export const VIDEO_OVERLAY_MAX_CUES = 10_000;
export const VIDEO_OVERLAY_DEFAULT_SCROLL_MS = 4_000;
export const VIDEO_OVERLAY_DEFAULT_FIXED_MS = 5_000;
const VIDEO_OVERLAY_LANES = 12;

export type VideoDanmakuDirection = "right_to_left" | "left_to_right";

export type VideoOverlaySettings = Readonly<{
  densityPercent: number;
  direction: VideoDanmakuDirection;
  regionPercent: number;
  opacityPercent: number;
}>;

export const VIDEO_OVERLAY_DEFAULT_SETTINGS: VideoOverlaySettings =
  Object.freeze({
    densityPercent: 100,
    direction: "right_to_left",
    regionPercent: 100,
    opacityPercent: 90,
  });

export type VideoOverlayHandle = Readonly<{
  setCues(cues: ReadonlyArray<TimedTextCue>): void;
  setSettings(settings: VideoOverlaySettings): void;
  setVisible(visible: boolean): void;
  clear(): void;
  dispose(): void;
}>;

type ActiveCue = Readonly<{
  cue: TimedTextCue;
  lane: number;
  laneSpan: number;
  startMs: number;
  endMs: number;
  durationMs: number;
}>;

function cueDuration(cue: TimedTextCue): number {
  if (cue.end_ms !== null && cue.end_ms > cue.start_ms) {
    return cue.end_ms - cue.start_ms;
  }
  return cue.mode === "scroll"
    ? VIDEO_OVERLAY_DEFAULT_SCROLL_MS
    : VIDEO_OVERLAY_DEFAULT_FIXED_MS;
}

function cueColor(cue: TimedTextCue): string {
  if (typeof cue.color === "string" && /^#[0-9A-Fa-f]{6}$/u.test(cue.color)) {
    return cue.color;
  }
  return "rgba(255,255,255,0.94)";
}

export function normalizeVideoOverlaySettings(
  settings: VideoOverlaySettings,
): VideoOverlaySettings {
  return Object.freeze({
    densityPercent: boundedPercent(settings.densityPercent, 10, 100),
    direction:
      settings.direction === "left_to_right"
        ? "left_to_right"
        : "right_to_left",
    regionPercent: boundedPercent(settings.regionPercent, 25, 100),
    opacityPercent: boundedPercent(settings.opacityPercent, 10, 100),
  });
}

export function videoOverlayCueVisibleAtDensity(
  cueIndex: number,
  densityPercent: number,
): boolean {
  const density = boundedPercent(densityPercent, 10, 100);
  return density >= 100 || (cueIndex * 67) % 100 < density;
}

export function normalizeVideoOverlayCues(
  cues: ReadonlyArray<TimedTextCue>,
): ReadonlyArray<TimedTextCue> {
  return Object.freeze(
    [...cues]
      .sort((left, right) => left.start_ms - right.start_ms)
      .slice(0, VIDEO_OVERLAY_MAX_CUES),
  );
}

function cueY(
  cue: TimedTextCue,
  lane: number,
  height: number,
  laneCount: number,
  regionPercent: number,
): number {
  const regionHeight = height * (regionPercent / 100);
  const laneStep = regionHeight / Math.max(1, laneCount);
  if (cue.mode === "bottom" || cue.mode === "subtitle") {
    return Math.max(14, height - (lane + 0.5) * laneStep);
  }
  return Math.min(height - 14, (lane + 0.5) * laneStep);
}

function boundedPercent(value: number, minimum: number, maximum: number) {
  return Number.isFinite(value)
    ? Math.max(minimum, Math.min(maximum, Math.round(value)))
    : maximum;
}

/**
 * Owns the canvas overlay for one tool-owned media element. Cues are drawn
 * against playback time; scroll cues move left across lanes and top/bottom
 * cues stay fixed for their bounded lifetime. Drawing is deterministic from
 * the playback position so seek and pause never mutate cue state.
 */
export function createVideoOverlayController(
  canvas: HTMLCanvasElement,
  getPositionMs: () => number,
  getPlaying: () => boolean,
  subscribePlayback?: (listener: () => void) => () => void,
): VideoOverlayHandle {
  const context = canvas.getContext("2d");
  let cues: ReadonlyArray<TimedTextCue> = [];
  let settings = VIDEO_OVERLAY_DEFAULT_SETTINGS;
  let visible = true;
  let disposed = false;
  let animationFrame: number | null = null;
  let active: ActiveCue[] = [];
  let nextCursor = 0;
  let lastPaintedPositionMs: number | null = null;
  let pixelRatio = 1;
  const subtitleLayouts = new Map<TimedTextCue, { lines: ReadonlyArray<{ text: string; width: number }>; lineHeight: number }>();

  function resize(): void {
    const rect = canvas.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) {
      pixelRatio = Number.isFinite(globalThis.devicePixelRatio) ? Math.max(1, globalThis.devicePixelRatio) : 1;
      canvas.width = Math.round(rect.width * pixelRatio);
      canvas.height = Math.round(rect.height * pixelRatio);
      subtitleLayouts.clear();
      lastPaintedPositionMs = null;
    }
  }

  function fontSize(cue: TimedTextCue): number {
    const percent = typeof cue.size_percent === "number" && Number.isFinite(cue.size_percent)
      ? Math.min(200, Math.max(25, cue.size_percent)) / 100 : 1;
    return (cue.mode === "subtitle" ? 18 : Math.max(16, Math.min(30, 22 + cue.text.length / 40))) * pixelRatio * percent;
  }

  function setFont(cue: TimedTextCue): void {
    if (context) context.font = `${fontSize(cue)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
  }

  function subtitleLayout(cue: TimedTextCue) {
    const cached = subtitleLayouts.get(cue);
    if (cached) return cached;
    setFont(cue);
    const maximum = Math.max(1, canvas.width - 32 * pixelRatio);
    const lines: Array<{ text: string; width: number }> = [];
    for (const source of cue.text.split(/\r?\n/u)) {
      let line = "";
      for (const character of source) {
        const next = line + character;
        if (line && (context?.measureText(next).width ?? 0) > maximum) {
          lines.push({ text: line, width: context?.measureText(line).width ?? 0 });
          line = character;
        } else line = next;
      }
      lines.push({ text: line, width: context?.measureText(line).width ?? 0 });
    }
    const layout = { lines, lineHeight: fontSize(cue) * 1.4 };
    subtitleLayouts.set(cue, layout);
    return layout;
  }

  function spawn(positionMs: number): void {
    while (nextCursor < cues.length) {
      const cueIndex = nextCursor;
      const cue = cues[nextCursor];
      if (cue === undefined || cue.start_ms > positionMs) break;
      nextCursor += 1;
      if (cue.end_ms !== null && cue.end_ms <= positionMs) continue;
      if (cue.mode !== "subtitle" && !videoOverlayCueVisibleAtDensity(cueIndex, settings.densityPercent)) {
        continue;
      }
      const durationMs = cueDuration(cue);
      const laneSpan = cue.mode === "subtitle" ? subtitleLayout(cue).lines.length : 1;
      active.push({
        cue,
        lane: findLane(positionMs, durationMs, cue, laneSpan),
        laneSpan,
        startMs: cue.start_ms,
        endMs: cue.start_ms + durationMs,
        durationMs,
      });
    }
  }

  function resetTimeline(positionMs: number): void {
    active = [];
    nextCursor = 0;
    while (nextCursor < cues.length) {
      const cue = cues[nextCursor];
      if (cue === undefined || cue.start_ms + cueDuration(cue) > positionMs) {
        break;
      }
      nextCursor += 1;
    }
  }

  function findLane(
    positionMs: number,
    durationMs: number,
    cue: TimedTextCue,
    laneSpan: number,
  ): number {
    const laneCount = Math.max(
      1,
      Math.round(VIDEO_OVERLAY_LANES * (cue.mode === "subtitle" ? 1 : settings.regionPercent / 100)),
    );
    const sameMode = active.filter((entry) => entry.cue.mode === cue.mode);
    for (let lane = 0; lane < laneCount; lane += 1) {
      const conflict = sameMode.some(
        (entry) =>
          (cue.mode === "subtitle" ? entry.lane < lane + laneSpan && entry.lane + entry.laneSpan > lane : entry.lane === lane) &&
          entry.endMs > positionMs &&
          entry.startMs < positionMs + durationMs,
      );
      if (!conflict) return lane;
    }
    return Math.floor(positionMs) % laneCount;
  }

  function draw(positionMs: number): void {
    if (context === null || canvas.width === 0 || canvas.height === 0) return;
    context.clearRect(0, 0, canvas.width, canvas.height);
    if (!visible || cues.length === 0) return;
    if (
      lastPaintedPositionMs === null ||
      positionMs < lastPaintedPositionMs - 100 ||
      positionMs > lastPaintedPositionMs + 2_000
    ) {
      resetTimeline(positionMs);
    }
    spawn(positionMs);
    const laneCount = Math.max(
      1,
      Math.round(VIDEO_OVERLAY_LANES * (settings.regionPercent / 100)),
    );
    active = active.filter((entry) => entry.endMs > positionMs);
    context.globalAlpha = settings.opacityPercent / 100;
    for (const entry of active) {
      const { cue } = entry;
      setFont(cue);
      const textWidth = context.measureText(cue.text).width;
      context.fillStyle = cueColor(cue);
      context.shadowColor = "rgba(0,0,0,0.85)";
      context.shadowBlur = 4;
      const elapsedMs = Math.max(0, positionMs - entry.startMs);
      const progress = Math.min(1, elapsedMs / entry.durationMs);
      const x =
        cue.mode === "scroll"
          ? settings.direction === "right_to_left"
            ? canvas.width - progress * (canvas.width + textWidth)
            : -textWidth + progress * (canvas.width + textWidth)
          : (canvas.width - textWidth) / 2;
      if (cue.mode === "subtitle") {
        context.globalAlpha = 1;
        const layout = subtitleLayout(cue);
        for (let index = 0; index < layout.lines.length; index += 1) {
          const line = layout.lines[index]!;
          context.fillText(line.text, (canvas.width - line.width) / 2,
            canvas.height - 14 * pixelRatio - (entry.lane + layout.lines.length - index - 1) * layout.lineHeight);
        }
      } else context.fillText(cue.text, x, cueY(cue, entry.lane, canvas.height, laneCount, settings.regionPercent));
      context.globalAlpha = settings.opacityPercent / 100;
      context.shadowBlur = 0;
    }
    context.globalAlpha = 1;
  }

  function frame(): void {
    if (disposed) return;
    const positionMs = getPositionMs();
    draw(positionMs);
    lastPaintedPositionMs = positionMs;
    if (getPlaying()) {
      animationFrame = globalThis.requestAnimationFrame(frame);
    } else {
      animationFrame = null;
    }
  }

  function ensureFrame(): void {
    if (disposed || animationFrame !== null) return;
    if (getPlaying()) {
      animationFrame = globalThis.requestAnimationFrame(frame);
    } else {
      const positionMs = getPositionMs();
      if (lastPaintedPositionMs === positionMs) return;
      draw(positionMs);
      lastPaintedPositionMs = positionMs;
    }
  }

  resize();
  const resizeObserver =
    typeof globalThis.ResizeObserver === "undefined"
      ? null
      : new globalThis.ResizeObserver(() => {
          resize();
          draw(getPositionMs());
        });
  resizeObserver?.observe(canvas);
  const unsubscribePlayback = subscribePlayback?.(() => ensureFrame()) ?? null;

  return Object.freeze({
    setCues(next: ReadonlyArray<TimedTextCue>): void {
      if (disposed) return;
      cues = normalizeVideoOverlayCues(next);
      subtitleLayouts.clear();
      active = [];
      nextCursor = 0;
      lastPaintedPositionMs = null;
      ensureFrame();
    },
    setSettings(next: VideoOverlaySettings): void {
      if (disposed) return;
      settings = normalizeVideoOverlaySettings(next);
      active = [];
      nextCursor = 0;
      lastPaintedPositionMs = null;
      ensureFrame();
    },
    setVisible(next: boolean): void {
      if (disposed || visible === next) return;
      visible = next;
      if (!visible) {
        active = [];
        nextCursor = 0;
        lastPaintedPositionMs = null;
        context?.clearRect(0, 0, canvas.width, canvas.height);
      }
      ensureFrame();
    },
    clear(): void {
      if (disposed) return;
      cues = [];
      active = [];
      nextCursor = 0;
      lastPaintedPositionMs = null;
      context?.clearRect(0, 0, canvas.width, canvas.height);
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      subtitleLayouts.clear();
      if (animationFrame !== null) {
        globalThis.cancelAnimationFrame(animationFrame);
        animationFrame = null;
      }
      resizeObserver?.disconnect();
      unsubscribePlayback?.();
      context?.clearRect(0, 0, canvas.width, canvas.height);
    },
  });
}
