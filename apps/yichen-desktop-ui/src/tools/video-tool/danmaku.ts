import { fetchVideoDanmakuPayload } from "../../platform/video-danmaku-runtime.js";
import type { TimedTextCue } from "../timed-text/index.js";

export type VideoDanmakuCue = Readonly<{
  time_ms: number;
  mode: "scroll" | "top" | "bottom";
  color: string | null;
  text: string;
}>;

const VIDEO_DANMAKU_MAX_CUES = 2_048;
const VIDEO_DANMAKU_MAX_TEXT_CHARS = 512;

function isVideoDanmakuCue(value: unknown): value is VideoDanmakuCue {
  if (value === null || typeof value !== "object") return false;
  const entry = value as Readonly<Record<string, unknown>>;
  return (
    typeof entry.time_ms === "number" &&
    Number.isSafeInteger(entry.time_ms) &&
    entry.time_ms >= 0 &&
    (entry.mode === "scroll" ||
      entry.mode === "top" ||
      entry.mode === "bottom") &&
    (entry.color === null || typeof entry.color === "string") &&
    typeof entry.text === "string" &&
    Array.from(entry.text).length > 0 &&
    Array.from(entry.text).length <= VIDEO_DANMAKU_MAX_TEXT_CHARS
  );
}

export async function fetchVideoDanmaku(
  cid: number,
): Promise<VideoDanmakuCue[]> {
  if (!Number.isSafeInteger(cid) || cid < 1) {
    throw new Error("video.danmaku_cid_invalid");
  }
  const raw = await fetchVideoDanmakuPayload(cid);
  if (!Array.isArray(raw)) {
    throw new Error("video.danmaku_response_invalid");
  }
  const cues: VideoDanmakuCue[] = [];
  for (const entry of raw) {
    if (!isVideoDanmakuCue(entry)) continue;
    cues.push(entry);
    if (cues.length >= VIDEO_DANMAKU_MAX_CUES) break;
  }
  return cues;
}

export function videoDanmakuCuesToTimedCues(
  cues: ReadonlyArray<VideoDanmakuCue>,
): TimedTextCue[] {
  return cues.map((cue, index) => {
    const durationMs = cue.mode === "scroll" ? 4_000 : 5_000;
    return Object.freeze({
      id: `danmaku-${index + 1}`,
      start_ms: cue.time_ms,
      end_ms: cue.time_ms + durationMs,
      text: cue.text,
      mode: cue.mode,
      color: cue.color,
    });
  });
}
