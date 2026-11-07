import {
  openLocalFileMediaSourceReference,
  openMediaSourceReference,
  openNetworkMediaSourceReference,
  releaseMediaSourceReference,
} from "../media-source.js";
import {
  createMusicTool,
  parseLyricsText,
  syncLyricsCues,
} from "../music-tool/index.js";
import type { StandardMusicTool } from "./types.js";

export const standardMusicTool: StandardMusicTool = Object.freeze({
  kind: "music_tool",
  packageId: "yichen.music",
  toolIds: Object.freeze([
    "yichen.music.control_playback",
    "yichen.music.open_local_source",
    "yichen.music.open_network_source",
    "yichen.music.parse_lyrics",
    "yichen.music.release_source",
    "yichen.music.sync_lyrics",
  ]),
  version: "0.1.0",
  featureSlices: Object.freeze([
    "music.file_picker",
    "music.lyrics.parse",
    "music.lyrics.sync",
    "music.playback",
    "music.source.local",
    "music.source.network",
  ]),
  create: createMusicTool,
  parseLyrics: parseLyricsText,
  syncLyrics: syncLyricsCues,
  openLocalReference: (request) =>
    openMediaSourceReference({ ...request, kind: "audio" }),
  openLocalFileMediaSourceReference: (request) =>
    openLocalFileMediaSourceReference({ ...request, kind: "audio" }),
  openNetworkReference: (request) =>
    openNetworkMediaSourceReference({ ...request, kind: "audio" }),
  releaseReference: releaseMediaSourceReference,
});

export function requireStandardMusicTool(): StandardMusicTool {
  return standardMusicTool;
}

export type { StandardMusicTool } from "./types.js";
