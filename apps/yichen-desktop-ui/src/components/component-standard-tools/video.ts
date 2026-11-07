import { createElement, useCallback } from "react";
import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  requireStandardVideoTool as requireHostVideoTool,
  type StandardVideoTool,
} from "../../tools/standard-tools/video.js";
import type { ComponentAuthorRuntimePort, LocalFileMediaSeed } from "../component-authoring-api.js";
import { captureLocalFileMediaSeed } from "./local-file-media-input.js";
import {
  assertComponentStandardToolFeature,
  assertComponentStandardToolFeatures,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";
import { authorizeComponentVideoToolHandle } from "../component-standard-tool-media-player-handle.js";
import type { VideoToolHandle } from "../../tools/video-tool/index.js";
import { assertComponentMediaFeatureAvailable, componentMediaAvailableFeatureSlices,
  componentMediaSourceProvider } from "../component-standard-tool-media-source-provider.js";

export { canonicalFileOpenFailure } from "../canonical-file-media-entry.js";

export type ComponentStandardVideoTool = Omit<StandardVideoTool, "openLocalFileMediaSourceReference"> & Readonly<{
  availableFeatureSlices: ReadonlyArray<string>;
  captureLocalFileMediaSeed: (seed: LocalFileMediaSeed) => LocalFileMediaSeed | null;
  resolveContentFingerprint?: (sourceId: string) => Promise<string>;
  openCanonicalFileReference?: (
    request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">,
  ) => Promise<CanonicalFileMediaSourceOpenResult>;
  openLocalFileMediaSourceReference?: (
    request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">,
  ) => Promise<MediaSourceOpenResult>;
}>;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentStandardVideoTool
>();

export function requireStandardVideoTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentStandardVideoTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostVideoTool();
  const openHostLocalFile = hostTool.openLocalFileMediaSourceReference;
  const provider = componentMediaSourceProvider(runtime);
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const Surface: StandardVideoTool["Surface"] = props => {
    const onHandleChange = useCallback((handle: VideoToolHandle | null) => {
      props.onHandleChange(handle === null ? null :
        authorizeComponentVideoToolHandle(handle, authorization, tool.parseTimedText));
    }, [props.onHandleChange]);
    assertComponentStandardToolFeature(authorization, "video.playback");
    return createElement(hostTool.Surface, { ...props, onHandleChange });
  };
  const tool: ComponentStandardVideoTool = Object.freeze({
    kind: hostTool.kind,
    packageId: hostTool.packageId,
    toolIds: hostTool.toolIds,
    version: hostTool.version,
    Surface,
    featureSlices: authorization.featureSlices,
    availableFeatureSlices: componentMediaAvailableFeatureSlices(runtime, authorization.featureSlices),
    captureLocalFileMediaSeed: seed => captureLocalFileMediaSeed(seed, "video"),
    ...(provider?.openCanonicalFileReference === undefined ? {} : {
      openCanonicalFileReference: (request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">) => {
        assertComponentStandardToolFeatures(authorization, ["video.playback", "video.source.local"]);
        return provider.openCanonicalFileReference!({
          ...request, component_id: runtime.componentId, instance_id: runtime.instanceId, kind: "video",
        });
      },
    }),
    ...((provider === undefined ? openHostLocalFile : provider.openLocalFileReference) === undefined ? {} : {
      openLocalFileMediaSourceReference: (request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">) => {
        assertComponentStandardToolFeatures(authorization, ["video.playback", "video.source.local"]);
        const captured = captureLocalFileMediaSeed({ ...request, kind: "video" }, "video");
        if (captured === null) throw new Error("media_source.reference_invalid");
        const scoped = {
          ...captured, component_id: runtime.componentId, instance_id: runtime.instanceId,
        };
        const current = componentMediaSourceProvider(runtime);
        const open = current === undefined ? openHostLocalFile : current.openLocalFileReference;
        if (open === undefined) {
          throw Object.assign(new Error("component.standard_tool_feature_unavailable"), {
            code: "component.standard_tool_feature_unavailable",
          });
        }
        return open(scoped);
      },
    }),
    ...(provider?.resolveFingerprint === undefined ? {} : {
      resolveContentFingerprint: async (sourceId: string) => {
        assertComponentStandardToolFeatures(authorization, ["video.playback", "video.source.local"]);
        const result = await provider.resolveFingerprint!({
          component_id: runtime.componentId, instance_id: runtime.instanceId, source_id: sourceId,
        });
        if (result.source_id !== sourceId || !/^[0-9a-f]{64}$/u.test(result.content_fingerprint)) {
          throw new Error("media_source.response_binding_invalid");
        }
        return result.content_fingerprint;
      },
    }),
    openLocalReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        "video.playback",
        "video.source.local",
      ]);
      const provider = componentMediaSourceProvider(runtime);
      if (provider !== undefined) return provider.openReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
        kind: "video",
      });
      return hostTool.openLocalReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    openNetworkReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        "video.playback",
        "video.source.network",
      ]);
      assertComponentMediaFeatureAvailable(runtime, "video.source.network");
      const provider = componentMediaSourceProvider(runtime);
      if (provider !== undefined) return provider.openNetworkReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
        kind: "video",
      });
      return hostTool.openNetworkReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    releaseReference: (request) => {
      assertComponentStandardToolFeature(authorization, "video.playback");
      if (!authorization.hasFeatureSlice("video.source.local") &&
          !authorization.hasFeatureSlice("video.source.network")) {
        assertComponentStandardToolFeature(authorization, "video.source.local");
      }
      return (componentMediaSourceProvider(runtime) ?? hostTool).releaseReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    parseTimedText: (bytes, sourceName, format) => {
      if (!authorization.hasFeatureSlice("video.subtitle.parse") &&
          !authorization.hasFeatureSlice("video.danmaku.parse")) {
        assertComponentStandardToolFeature(authorization, "video.subtitle.parse");
      }
      const document = hostTool.parseTimedText(bytes, sourceName, format);
      // ASS/SSA serve both track kinds; rendering remains separately scoped.
      if (document.format !== "ass" && document.format !== "ssa") {
        assertComponentStandardToolFeature(authorization,
          document.format === "bilibili_xml" || document.format === "dplayer_json"
            ? "video.danmaku.parse" : "video.subtitle.parse");
      }
      return document;
    },
    danmakuToTimedCues: comments => {
      assertComponentStandardToolFeature(authorization, "video.danmaku.parse");
      return hostTool.danmakuToTimedCues(comments);
    },
    fetchDanmaku: (cid) => {
      assertComponentStandardToolFeature(authorization, "video.danmaku.fetch");
      assertComponentMediaFeatureAvailable(runtime, "video.danmaku.fetch");
      return hostTool.fetchDanmaku(cid);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  MediaPlayerHandle,
  MediaPlayerSnapshot,
} from "../../tools/media-player/index.js";
export type { TimedTextCue } from "../../tools/timed-text/index.js";
export type { CanonicalFileMediaSourceOpenRequest, CanonicalFileMediaSourceOpenResult };
export type { LocalFileMediaSourceOpenRequest, MediaSourceOpenResult };
export type {
  VideoDanmakuDirection,
  VideoOverlaySettings,
  VideoToolHandle,
  VideoToolSurfaceProps,
} from "../../tools/video-tool/index.js";
