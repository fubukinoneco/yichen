import { createElement, type RefObject, useEffect, useRef } from "react";
import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";

import type {
  MediaPlayerCreateOptions,
  MediaPlayerErrorCode,
  MediaPlayerHandle,
  MediaPlayerListener,
  MediaPlayerSnapshot,
  MediaPlayerSource,
  MediaPlayerStatus,
  MediaPlayerToolError,
} from "../../tools/media-player/index.js";
import {
  requireStandardMediaPlayerTool as requireHostMediaPlayerTool,
  type StandardMediaPlayerTool,
} from "../../tools/standard-tools/media-player.js";
import type { ComponentAuthorRuntimePort, LocalFileMediaSeed } from "../component-authoring-api.js";
import { captureLocalFileMediaSeed } from "./local-file-media-input.js";
import {
  assertComponentStandardToolFeature,
  assertComponentStandardToolFeatures,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";
import { authorizeComponentMediaPlayerHandle } from "../component-standard-tool-media-player-handle.js";
import { assertComponentMediaFeatureAvailable, componentMediaAvailableFeatureSlices,
  componentMediaSourceProvider } from "../component-standard-tool-media-source-provider.js";

export type ComponentStandardMediaPlayerTool = Omit<StandardMediaPlayerTool, "openLocalFileMediaSourceReference"> &
  Readonly<{
    Surface: typeof StandardMediaSurface;
    availableFeatureSlices: ReadonlyArray<string>;
    captureLocalFileMediaSeed: (seed: LocalFileMediaSeed) => LocalFileMediaSeed | null;
    openCanonicalFileReference?: (
      request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id">,
    ) => Promise<CanonicalFileMediaSourceOpenResult>;
    openLocalFileMediaSourceReference?: (
      request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id">,
    ) => Promise<MediaSourceOpenResult>;
  }>;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentStandardMediaPlayerTool
>();

export function requireStandardMediaPlayerTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentStandardMediaPlayerTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostMediaPlayerTool();
  const { openLocalFileMediaSourceReference: openHostLocalFile, ...hostSurface } = hostTool;
  const provider = componentMediaSourceProvider(runtime);
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const tool: ComponentStandardMediaPlayerTool = Object.freeze({
    ...hostSurface,
    Surface: StandardMediaSurface,
    featureSlices: authorization.featureSlices,
    availableFeatureSlices: componentMediaAvailableFeatureSlices(runtime, authorization.featureSlices),
    captureLocalFileMediaSeed,
    ...(provider?.openCanonicalFileReference === undefined ? {} : {
      openCanonicalFileReference: (request: Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id">) => {
        assertComponentStandardToolFeatures(authorization, [
          request.kind === "video" ? "media.video" : "media.audio", "media.source.reference",
        ]);
        return provider.openCanonicalFileReference!({
          ...request, component_id: runtime.componentId, instance_id: runtime.instanceId,
        });
      },
    }),
    ...((provider === undefined ? openHostLocalFile : provider.openLocalFileReference) === undefined ? {} : {
      openLocalFileMediaSourceReference: (request: Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id">) => {
        assertComponentStandardToolFeatures(authorization, [
          request.kind === "video" ? "media.video" : "media.audio", "media.source.reference",
        ]);
        const captured = captureLocalFileMediaSeed(request);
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
    create: (options) => {
      assertComponentStandardToolFeature(authorization, "media.lifecycle");
      if (
        !authorization.hasFeatureSlice("media.audio") &&
        !authorization.hasFeatureSlice("media.video")
      ) {
        assertComponentStandardToolFeature(authorization, "media.audio");
      }
      return authorizeComponentMediaPlayerHandle(
        hostTool.create(options),
        authorization,
      );
    },
    createForElement: (element, options) => {
      assertComponentStandardToolFeature(authorization, "media.lifecycle");
      const mediaSlice =
        element.tagName.toLowerCase() === "video"
          ? "media.video"
          : "media.audio";
      assertComponentStandardToolFeature(authorization, mediaSlice);
      return authorizeComponentMediaPlayerHandle(
        hostTool.createForElement(element, options),
        authorization,
      );
    },
    openReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        request.kind === "video" ? "media.video" : "media.audio",
        "media.source.reference",
      ]);
      return (componentMediaSourceProvider(runtime) ?? hostTool).openReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    releaseReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        "media.lifecycle",
        "media.source.reference",
      ]);
      return (componentMediaSourceProvider(runtime) ?? hostTool).releaseReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
    openNetworkReference: (request) => {
      assertComponentStandardToolFeatures(authorization, [
        request.kind === "video" ? "media.video" : "media.audio",
        "media.source.network",
      ]);
      assertComponentMediaFeatureAvailable(runtime, "media.source.network");
      return (componentMediaSourceProvider(runtime) ?? hostTool).openNetworkReference({
        ...request,
        component_id: runtime.componentId,
        instance_id: runtime.instanceId,
      });
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

type StandardMediaSurfaceProps = Readonly<{
  ariaLabel: string;
  className?: string;
  kind: "audio" | "video";
  onHandleChange: (handle: MediaPlayerHandle | null) => void;
  options?: MediaPlayerCreateOptions;
  tool: StandardMediaPlayerTool;
}>;

/**
 * Owns the browser element for an authored component so it receives only an
 * authorized media handle rather than a raw DOM reference.
 */
function StandardMediaSurface({
  ariaLabel,
  className,
  kind,
  onHandleChange,
  options,
  tool,
}: StandardMediaSurfaceProps) {
  const elementRef = useRef<HTMLMediaElement>(null);
  useEffect(() => {
    const element = elementRef.current;
    if (element === null) return;
    const handle = tool.createForElement(element, options);
    onHandleChange(handle);
    return () => {
      onHandleChange(null);
      handle.dispose();
    };
  }, [onHandleChange, options, tool]);

  return createElement(kind, {
    "aria-label": ariaLabel,
    className,
    controls: false,
    playsInline: kind === "video" ? true : undefined,
    ref: elementRef as RefObject<HTMLAudioElement | HTMLVideoElement | null>,
  });
}

export type {
  MediaPlayerCreateOptions,
  MediaPlayerErrorCode,
  MediaPlayerHandle,
  MediaPlayerListener,
  MediaPlayerSnapshot,
  MediaPlayerSource,
  MediaPlayerStatus,
  MediaPlayerToolError,
  StandardMediaPlayerTool,
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenResult,
};
