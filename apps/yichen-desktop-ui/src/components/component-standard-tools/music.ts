import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  requireStandardMusicTool as requireHostMusicTool,
  type StandardMusicTool,
} from "../../tools/standard-tools/music.js";
import type { ComponentAuthorRuntimePort, LocalFileMediaSeed } from "../component-authoring-api.js";
import type { MusicToolHandle } from "../../tools/music-tool/index.js";
import { captureLocalFileMediaSeed } from "./local-file-media-input.js";
import {
  assertComponentStandardToolFeature,
  assertComponentStandardToolFeatures,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";
import { authorizeComponentMediaPlayerHandle } from "../component-standard-tool-media-player-handle.js";
import { assertComponentMediaFeatureAvailable, componentMediaAvailableFeatureSlices,
  componentMediaSourceProvider } from "../component-standard-tool-media-source-provider.js";

export { canonicalFileOpenFailure } from "../canonical-file-media-entry.js";

export type ComponentStandardMusicTool = Omit<StandardMusicTool, "openLocalFileMediaSourceReference"> & Readonly<{
  availableFeatureSlices: ReadonlyArray<string>;
  captureLocalFileMediaSeed: (seed: LocalFileMediaSeed) => LocalFileMediaSeed | null;
  openCanonicalFileReference?: (
    request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">,
  ) => Promise<CanonicalFileMediaSourceOpenResult>;
  openLocalFileMediaSourceReference?: (
    request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">,
  ) => Promise<MediaSourceOpenResult>;
}>;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentStandardMusicTool
>();

export function requireStandardMusicTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentStandardMusicTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostMusicTool();
  const openHostLocalFile = hostTool.openLocalFileMediaSourceReference;
  const provider = componentMediaSourceProvider(runtime);
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const tool: ComponentStandardMusicTool = Object.freeze({
    kind: hostTool.kind,
    packageId: hostTool.packageId,
    toolIds: hostTool.toolIds,
    version: hostTool.version,
    featureSlices: authorization.featureSlices,
    availableFeatureSlices: componentMediaAvailableFeatureSlices(runtime, authorization.featureSlices),
    captureLocalFileMediaSeed: seed => captureLocalFileMediaSeed(seed, "audio"),
    create: options => {
      assertComponentStandardToolFeature(authorization, "music.playback");
      const handle = hostTool.create(options);
      return Object.freeze<MusicToolHandle>({
        media: authorizeComponentMediaPlayerHandle(handle.media, authorization, "music"),
        parseLyrics: (bytes, sourceName, format) => tool.parseLyrics(bytes, sourceName, format),
        syncLyrics: (cues, positionMs) => tool.syncLyrics(cues, positionMs),
      });
    },
    ...(provider?.openCanonicalFileReference === undefined ? {} : {
      openCanonicalFileReference: (request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">) => {
        assertComponentStandardToolFeatures(authorization, ["music.playback", "music.source.local"]);
        return provider.openCanonicalFileReference!({
          ...request, component_id: runtime.componentId, instance_id: runtime.instanceId, kind: "audio",
        });
      },
    }),
    ...((provider === undefined ? openHostLocalFile : provider.openLocalFileReference) === undefined ? {} : {
      openLocalFileMediaSourceReference: (request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id" | "kind">) => {
        assertComponentStandardToolFeatures(authorization, ["music.playback", "music.source.local"]);
        const captured = captureLocalFileMediaSeed({ ...request, kind: "audio" }, "audio");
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
    parseLyrics: (bytes, sourceName, format) => {
      assertComponentStandardToolFeatures(authorization, [
        "music.lyrics.parse",
      ]);
      return hostTool.parseLyrics(bytes, sourceName, format);
    },
    syncLyrics: (cues, positionMs) => {
      assertComponentStandardToolFeatures(authorization, ["music.lyrics.sync"]);
      return hostTool.syncLyrics(cues, positionMs);
    },
    openLocalReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        "music.playback",
        "music.source.local",
      ]);
      const provider = componentMediaSourceProvider(runtime);
      if (provider !== undefined) return provider.openReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
        kind: "audio",
      });
      return hostTool.openLocalReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    openNetworkReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        "music.playback",
        "music.source.network",
      ]);
      assertComponentMediaFeatureAvailable(runtime, "music.source.network");
      const provider = componentMediaSourceProvider(runtime);
      if (provider !== undefined) return provider.openNetworkReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
        kind: "audio",
      });
      return hostTool.openNetworkReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    releaseReference: (request) => {
      assertComponentStandardToolFeature(authorization, "music.playback");
      if (!authorization.hasFeatureSlice("music.source.local") &&
          !authorization.hasFeatureSlice("music.source.network")) {
        assertComponentStandardToolFeature(authorization, "music.source.local");
      }
      return (componentMediaSourceProvider(runtime) ?? hostTool).releaseReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type { MusicToolHandle } from "../../tools/music-tool/index.js";
export type { CanonicalFileMediaSourceOpenRequest, CanonicalFileMediaSourceOpenResult };
export type { LocalFileMediaSourceOpenRequest, MediaSourceOpenResult };
