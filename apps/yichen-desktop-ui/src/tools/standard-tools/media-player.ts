import {
  createMediaPlayer,
  createMediaPlayerForElement,
} from "../media-player/index.js";
import {
  openLocalFileMediaSourceReference,
  openMediaSourceReference,
  openNetworkMediaSourceReference,
  releaseMediaSourceReference,
} from "../media-source.js";
import type { StandardMediaPlayerTool } from "./types.js";

export const standardMediaPlayerTool: StandardMediaPlayerTool = Object.freeze({
  kind: "media_player",
  packageId: "yichen.media_player",
  toolIds: Object.freeze([
    "yichen.media_player.open_network_reference",
    "yichen.media_player.open_reference",
    "yichen.media_player.playback",
    "yichen.media_player.release_reference",
  ]),
  version: "0.3.0",
  featureSlices: Object.freeze([
    "media.audio",
    "media.events",
    "media.lifecycle",
    "media.playback",
    "media.seek",
    "media.source.bytes",
    "media.source.network",
    "media.source.reference",
    "media.video",
    "media.volume",
  ]),
  create: createMediaPlayer,
  createForElement: createMediaPlayerForElement,
  openReference: openMediaSourceReference,
  openLocalFileMediaSourceReference,
  openNetworkReference: openNetworkMediaSourceReference,
  releaseReference: releaseMediaSourceReference,
});

export function requireStandardMediaPlayerTool(): StandardMediaPlayerTool {
  return standardMediaPlayerTool;
}

export type { StandardMediaPlayerTool } from "./types.js";
