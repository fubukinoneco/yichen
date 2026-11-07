import {
  requireStandardTimedTextTool as requireHostTimedTextTool,
  type StandardTimedTextTool,
} from "../../tools/standard-tools/timed-text.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardTimedTextTool
>();

export function requireStandardTimedTextTool(
  runtime: ComponentAuthorRuntimePort,
): StandardTimedTextTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const host = requireHostTimedTextTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const tool: StandardTimedTextTool = Object.freeze({
    ...host,
    featureSlices: authorization.featureSlices,
    parse: (...args) => {
      assertComponentStandardToolFeature(authorization, "timed_text.parse");
      return host.parse(...args);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  TimedTextCue,
  TimedTextDocument,
  TimedTextFormat,
  TimedTextParseInput,
} from "../../tools/timed-text/index.js";
export type { StandardTimedTextTool };
