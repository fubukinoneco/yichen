import { parseTimedText } from "../timed-text/index.js";
import type { StandardTimedTextTool } from "./types.js";

export const standardTimedTextTool: StandardTimedTextTool = Object.freeze({
  kind: "timed_text_parser",
  packageId: "yichen.timed_text",
  toolIds: Object.freeze(["yichen.timed_text.parse"]),
  version: "0.1.0",
  featureSlices: Object.freeze(["timed_text.parse"]),
  parse: parseTimedText,
});

export function requireStandardTimedTextTool(): StandardTimedTextTool {
  return standardTimedTextTool;
}

export type { StandardTimedTextTool } from "./types.js";
