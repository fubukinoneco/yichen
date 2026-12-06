import {
  openLocalFileMediaSourceReference,
  openMediaSourceReference,
  openNetworkMediaSourceReference,
  releaseMediaSourceReference,
} from "../media-source.js";
import { parseTimedText } from "../timed-text/index.js";
import {
  fetchVideoDanmaku,
  VideoToolSurface,
  videoDanmakuCuesToTimedCues,
} from "../video-tool/index.js";
import type { StandardVideoTool } from "./types.js";

export const standardVideoTool: StandardVideoTool = Object.freeze({
  kind: "video_tool",
  packageId: "yichen.video",
  toolIds: Object.freeze([
    "yichen.video.control_playback",
    "yichen.video.danmaku_fetch",
    "yichen.video.open_local_source",
    "yichen.video.open_network_source",
    "yichen.video.parse_timed_text",
    "yichen.video.release_source",
    "yichen.video.set_overlay",
  ]),
  version: "0.1.0",
  featureSlices: Object.freeze([
    "video.danmaku.fetch",
    "video.danmaku.overlay",
    "video.danmaku.parse",
    "video.file_picker",
    "video.playback",
    "video.source.local",
    "video.source.network",
    "video.subtitle.overlay",
    "video.subtitle.parse",
  ]),
  Surface: VideoToolSurface,
  openLocalReference: (request) =>
    openMediaSourceReference({ ...request, kind: "video" }),
  openLocalFileMediaSourceReference: (request) =>
    openLocalFileMediaSourceReference({ ...request, kind: "video" }),
  openNetworkReference: (request) =>
    openNetworkMediaSourceReference({ ...request, kind: "video" }),
  releaseReference: releaseMediaSourceReference,
  parseTimedText: (bytes, sourceName, format) =>
    parseTimedText({ bytes, source_name: sourceName, format }),
  fetchDanmaku: fetchVideoDanmaku,
  danmakuToTimedCues: videoDanmakuCuesToTimedCues,
});

export function requireStandardVideoTool(): StandardVideoTool {
  return standardVideoTool;
}

export type { StandardVideoTool } from "./types.js";
