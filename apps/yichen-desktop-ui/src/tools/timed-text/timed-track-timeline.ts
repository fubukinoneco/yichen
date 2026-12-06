import {
  parseTimedText,
  TIMED_TEXT_MAX_CUES,
  TIMED_TEXT_MAX_CUE_TEXT,
  TIMED_TEXT_MAX_TIME_MS,
  type TimedTextCue,
  type TimedTextDocument,
  type TimedTextFormat,
} from "./timed-text.js";
import { syncLyricsCues } from "../music-tool/music-tool.js";
import {
  VIDEO_OVERLAY_DEFAULT_FIXED_MS,
  VIDEO_OVERLAY_DEFAULT_SCROLL_MS,
} from "../video-tool/video-overlay.js";

export type TimedTrackKind = "subtitle" | "lyric" | "danmaku";
export interface TimedTrack {
  readonly id: string;
  readonly kind: TimedTrackKind;
  readonly document: TimedTextDocument;
  readonly offsetMs: number;
  readonly enabled: boolean;
}
export interface TimedTrackInput {
  id: string;
  kind: TimedTrackKind;
  document: TimedTextDocument;
  offsetMs?: number;
  enabled?: boolean;
}
export interface TimedTrackParseInput extends Omit<TimedTrackInput, "document"> {
  bytes: Uint8Array;
  sourceName: string;
  format?: TimedTextFormat | null;
}
export interface TimedTrackCue { readonly trackId: string; readonly cue: TimedTextCue; }
export interface TimedTrackFrame {
  readonly positionMs: number;
  readonly subtitles: ReadonlyArray<TimedTrackCue>;
  readonly lyrics: ReadonlyArray<TimedTrackCue>;
  readonly danmaku: ReadonlyArray<TimedTrackCue>;
}
export interface TimedTrackTimeline {
  setTrack(input: TimedTrackInput): void;
  parseTrack(input: TimedTrackParseInput): TimedTextDocument;
  setOffset(id: string, offsetMs: number): void;
  setEnabled(id: string, enabled: boolean): void;
  removeTrack(id: string): void;
  snapshot(): ReadonlyArray<TimedTrack>;
  at(positionMs: number): TimedTrackFrame;
  presentationCues(kinds?: ReadonlyArray<TimedTrackKind>): ReadonlyArray<TimedTextCue>;
  subscribe(listener: () => void): () => void;
  clear(): void;
  dispose(): void;
}

const FORMATS: Readonly<Record<TimedTrackKind, ReadonlyArray<TimedTextFormat>>> = Object.freeze({
  subtitle: Object.freeze(["srt", "vtt", "ass", "ssa"] as const),
  lyric: Object.freeze(["lrc", "srt", "vtt"] as const),
  danmaku: Object.freeze(["ass", "ssa", "bilibili_xml", "dplayer_json"] as const),
});
export const MULTIMEDIA_MAX_TRACKS = 16;

export function assertTimedTrackFormat(kind: TimedTrackKind, format: TimedTextFormat): void {
  if (!Object.hasOwn(FORMATS, kind) || !FORMATS[kind].includes(format)) {
    throw new Error("multimedia.timed_text_format_mismatch");
  }
}

function validOffset(offsetMs: number): number {
  if (!Number.isSafeInteger(offsetMs) || Math.abs(offsetMs) > TIMED_TEXT_MAX_TIME_MS) {
    throw new Error("multimedia.invalid_timed_text_offset");
  }
  return offsetMs;
}

function danmakuDuration(cue: TimedTextCue): number {
  return cue.mode === "scroll" || cue.mode === undefined ? VIDEO_OVERLAY_DEFAULT_SCROLL_MS : VIDEO_OVERLAY_DEFAULT_FIXED_MS;
}

function copyDocument(document: TimedTextDocument): TimedTextDocument {
  if (!Array.isArray(document?.cues) || document.cues.length > TIMED_TEXT_MAX_CUES) {
    throw new Error("multimedia.invalid_timed_text_document");
  }
  const cues = document.cues.map((cue) => {
    if (typeof cue?.id !== "string" || cue.id.length > 256 ||
      typeof cue.text !== "string" || Array.from(cue.text).length > TIMED_TEXT_MAX_CUE_TEXT ||
      !Number.isSafeInteger(cue.start_ms) || cue.start_ms < 0 || cue.start_ms > TIMED_TEXT_MAX_TIME_MS ||
      !(cue.end_ms === null || (Number.isSafeInteger(cue.end_ms) && cue.end_ms >= cue.start_ms && cue.end_ms <= TIMED_TEXT_MAX_TIME_MS)) ||
      !(cue.mode === undefined || ["scroll", "top", "bottom", "subtitle"].includes(cue.mode))) {
      throw new Error("multimedia.invalid_timed_text_cue");
    }
    return Object.freeze({
      id: cue.id, start_ms: cue.start_ms, end_ms: cue.end_ms, text: cue.text,
      ...(cue.mode === undefined ? {} : { mode: cue.mode }),
      ...(typeof cue.color === "string" && /^#[0-9a-f]{6}$/iu.test(cue.color) ? { color: cue.color } : {}),
      ...(Number.isFinite(cue.size_percent) ? { size_percent: Math.min(200, Math.max(25, cue.size_percent!)) } : {}),
    });
  }).sort((left, right) => left.start_ms - right.start_ms);
  return Object.freeze({ format: document.format, cues: Object.freeze(cues), metadata: Object.freeze({ ...document.metadata }) });
}

export function createTimedTrackTimeline(): TimedTrackTimeline {
  const tracks = new Map<string, TimedTrack>();
  const listeners = new Set<() => void>();
  let disposed = false;
  const usable = (): void => { if (disposed) throw new Error("multimedia.timeline_disposed"); };
  const emit = (): void => { for (const listener of listeners) { try { listener(); } catch { /* Isolate presentation subscribers. */ } } };
  const requireTrack = (id: string): TimedTrack => {
    const track = tracks.get(id);
    if (track === undefined) throw new Error("multimedia.timed_text_track_missing");
    return track;
  };
  const snapshot = (): ReadonlyArray<TimedTrack> => Object.freeze([...tracks.values()]);
  const setTrack = (input: TimedTrackInput): void => {
    usable();
    if (typeof input.id !== "string" || !/^[A-Za-z0-9._:-]{1,128}$/u.test(input.id) ||
      (!tracks.has(input.id) && tracks.size >= MULTIMEDIA_MAX_TRACKS)) {
      throw new Error("multimedia.invalid_timed_text_track");
    }
    assertTimedTrackFormat(input.kind, input.document?.format);
    const document = copyDocument(input.document);
    const totalCues = [...tracks.values()].reduce((total, track) => total + (track.id === input.id ? 0 : track.document.cues.length), document.cues.length);
    if (totalCues > TIMED_TEXT_MAX_CUES) throw new Error("multimedia.timed_text_cue_limit");
    tracks.set(input.id, Object.freeze({ id: input.id, kind: input.kind, document, offsetMs: validOffset(input.offsetMs ?? 0), enabled: input.enabled ?? true }));
    emit();
  };
  return Object.freeze({
    setTrack,
    parseTrack(input: TimedTrackParseInput): TimedTextDocument {
      usable();
      const document = parseTimedText({ bytes: input.bytes, source_name: input.sourceName, format: input.format ?? null });
      setTrack({ ...input, document });
      return document;
    },
    setOffset(id: string, offsetMs: number): void { usable(); tracks.set(id, Object.freeze({ ...requireTrack(id), offsetMs: validOffset(offsetMs) })); emit(); },
    setEnabled(id: string, enabled: boolean): void { usable(); tracks.set(id, Object.freeze({ ...requireTrack(id), enabled })); emit(); },
    removeTrack(id: string): void { usable(); if (tracks.delete(id)) emit(); },
    snapshot,
    at(positionMs: number): TimedTrackFrame {
      usable();
      if (!Number.isFinite(positionMs) || positionMs < 0) throw new Error("multimedia.invalid_timeline_position");
      const subtitles: TimedTrackCue[] = [], lyrics: TimedTrackCue[] = [], danmaku: TimedTrackCue[] = [];
      for (const track of tracks.values()) {
        if (!track.enabled) continue;
        const local = positionMs - track.offsetMs;
        if (local < 0) continue;
        if (track.kind === "lyric") {
          const cue = syncLyricsCues(track.document.cues, local);
          if (cue !== null) lyrics.push(Object.freeze({ trackId: track.id, cue }));
          continue;
        }
        for (const cue of track.document.cues) {
          if (cue.start_ms > local) break;
          const end = cue.end_ms ?? (track.kind === "danmaku" ? cue.start_ms + danmakuDuration(cue) : TIMED_TEXT_MAX_TIME_MS);
          if (local < end) (track.kind === "subtitle" ? subtitles : danmaku).push(Object.freeze({ trackId: track.id, cue }));
        }
      }
      return Object.freeze({ positionMs, subtitles: Object.freeze(subtitles), lyrics: Object.freeze(lyrics), danmaku: Object.freeze(danmaku) });
    },
    presentationCues(kinds?: ReadonlyArray<TimedTrackKind>): ReadonlyArray<TimedTextCue> {
      usable();
      const cues: TimedTextCue[] = [];
      for (const track of tracks.values()) {
        if (kinds !== undefined && !kinds.includes(track.kind)) continue;
        if (!track.enabled) continue;
        const sourceCues = track.document.cues;
        const lyricEnds = new Array<number | null>(sourceCues.length).fill(null);
        if (track.kind === "lyric") {
          let groupStart = 0;
          while (groupStart < sourceCues.length) {
            let groupEnd = groupStart + 1;
            while (groupEnd < sourceCues.length && sourceCues[groupEnd]?.start_ms === sourceCues[groupStart]?.start_ms) groupEnd += 1;
            lyricEnds.fill(sourceCues[groupEnd]?.start_ms ?? null, groupStart, groupEnd);
            groupStart = groupEnd;
          }
        }
        for (let index = 0; index < sourceCues.length; index += 1) {
          const cue = sourceCues[index]!;
          const start = cue.start_ms + track.offsetMs;
          const end = cue.end_ms === null
            ? track.kind === "lyric" ? Math.min(TIMED_TEXT_MAX_TIME_MS, (lyricEnds[index] ?? TIMED_TEXT_MAX_TIME_MS) + track.offsetMs)
              : track.kind === "subtitle" ? TIMED_TEXT_MAX_TIME_MS
                : cue.start_ms + danmakuDuration(cue) + track.offsetMs
            : cue.end_ms + track.offsetMs;
          if (start > TIMED_TEXT_MAX_TIME_MS || (end !== null && end <= 0)) continue;
          // A negative presentation start preserves already elapsed scrolling after an advance offset.
          cues.push(Object.freeze({ ...cue, id: `${track.id}:${cue.id}`, start_ms: start, end_ms: end === null ? null : Math.min(TIMED_TEXT_MAX_TIME_MS, end), mode: track.kind === "danmaku" ? cue.mode ?? "scroll" : "subtitle" }));
        }
      }
      return Object.freeze(cues.sort((left, right) => left.start_ms - right.start_ms));
    },
    subscribe(listener: () => void): () => void { usable(); listeners.add(listener); return () => { listeners.delete(listener); }; },
    clear(): void { usable(); if (tracks.size === 0) return; tracks.clear(); emit(); },
    dispose(): void { if (disposed) return; disposed = true; tracks.clear(); emit(); listeners.clear(); },
  });
}
