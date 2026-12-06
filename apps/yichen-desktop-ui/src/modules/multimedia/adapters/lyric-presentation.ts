import type { TimedTrack, TimedTrackCue } from "../../../tools/timed-text/timed-track-timeline.js";

export interface LyricLine {
  readonly id: string;
  readonly trackId: string;
  readonly cueId: string;
  readonly text: string;
  readonly positionMs: number;
}
export interface LyricPresentation {
  readonly resource: string;
  readonly lines: ReadonlyArray<LyricLine>;
  readonly activeIds: ReadonlyArray<string>;
}

export function lyricLineId(trackId: string, cueId: string): string {
  return JSON.stringify([trackId, cueId]);
}

/** Presentation only: parsing, validation and active-cue timing remain in the shared timeline. */
export function lyricLines(tracks: ReadonlyArray<TimedTrack>): ReadonlyArray<LyricLine> {
  const lines: LyricLine[] = [];
  for (const track of tracks) {
    if (track.kind !== "lyric" || !track.enabled) continue;
    for (const cue of track.document.cues) {
      const position = cue.start_ms + track.offsetMs;
      if (!cue.text.trim() || !Number.isFinite(position)) continue;
      lines.push(Object.freeze({ id: lyricLineId(track.id, cue.id), trackId: track.id, cueId: cue.id,
        text: cue.text, positionMs: Math.max(0, position) }));
    }
  }
  lines.sort((left, right) => left.positionMs - right.positionMs);
  return Object.freeze(lines);
}

export function activeLyricIds(cues: ReadonlyArray<TimedTrackCue>): ReadonlyArray<string> {
  return cues.filter(item => item.cue.text.trim()).map(item => lyricLineId(item.trackId, item.cue.id));
}
