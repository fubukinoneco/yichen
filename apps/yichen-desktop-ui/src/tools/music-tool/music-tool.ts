import {
  createMediaPlayer,
  type MediaPlayerCreateOptions,
  type MediaPlayerHandle,
} from "../media-player/index.js";
import {
  parseTimedText,
  type TimedTextCue,
  type TimedTextDocument,
} from "../timed-text/index.js";

export type MusicLyricsFormat = "lrc" | "srt" | "vtt" | null;

export type MusicToolHandle = Readonly<{
  media: MediaPlayerHandle;
  parseLyrics(
    bytes: Uint8Array,
    sourceName: string,
    format?: MusicLyricsFormat,
  ): TimedTextDocument;
  syncLyrics(
    cues: ReadonlyArray<TimedTextCue>,
    positionMs: number,
  ): TimedTextCue | null;
}>;

export function parseLyricsText(
  bytes: Uint8Array,
  sourceName: string,
  format: MusicLyricsFormat = null,
): TimedTextDocument {
  return parseTimedText({ bytes, source_name: sourceName, format });
}

export function syncLyricsCues(
  cues: ReadonlyArray<TimedTextCue>,
  positionMs: number,
): TimedTextCue | null {
  let current: TimedTextCue | null = null;
  for (const cue of cues) {
    if (positionMs < cue.start_ms) break;
    if (cue.end_ms === null) {
      current = cue;
    } else if (positionMs <= cue.end_ms) {
      current = cue;
    } else {
      current = null;
    }
  }
  return current;
}

export function createMusicTool(
  options: MediaPlayerCreateOptions = {},
): MusicToolHandle {
  const media = createMediaPlayer({ preload: "metadata", ...options });
  return Object.freeze({
    media,
    parseLyrics: (bytes, sourceName, format = null) =>
      parseLyricsText(bytes, sourceName, format),
    syncLyrics: syncLyricsCues,
  });
}
