import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  LocalFileMediaSourceOpenRequest,
  MediaSourceFingerprintRequest,
  MediaSourceFingerprintResult,
  MediaSourceOpenRequest,
  MediaSourceOpenResult,
  MediaSourceReleaseRequest,
  MediaSourceReleaseResult,
  NetworkMediaSourceOpenRequest,
  NetworkMediaSourceOpenResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";

export type ComponentMediaSourceProvider = Readonly<{
  networkReferenceAvailable: boolean;
  openReference(request: MediaSourceOpenRequest): Promise<MediaSourceOpenResult>;
  releaseReference(request: MediaSourceReleaseRequest): Promise<MediaSourceReleaseResult>;
  openNetworkReference(request: NetworkMediaSourceOpenRequest): Promise<NetworkMediaSourceOpenResult>;
  openCanonicalFileReference?(request: CanonicalFileMediaSourceOpenRequest): Promise<CanonicalFileMediaSourceOpenResult>;
  openLocalFileReference?(request: LocalFileMediaSourceOpenRequest): Promise<MediaSourceOpenResult>;
  resolveFingerprint?(request: MediaSourceFingerprintRequest): Promise<MediaSourceFingerprintResult>;
}>;

const providers = new WeakMap<ComponentAuthorRuntimePort, ComponentMediaSourceProvider>();

/** Native hosts bind source operations without replacing the existing player or its authorization. */
export function bindComponentMediaSourceProvider(
  runtime: ComponentAuthorRuntimePort,
  provider: ComponentMediaSourceProvider,
): () => void {
  if (providers.has(runtime)) throw new Error("component.media_provider_already_bound");
  const scope = (request: { component_id: string; instance_id: string }) => {
    if (request.component_id !== runtime.componentId || request.instance_id !== runtime.instanceId) {
      throw new Error("component.tool_scope_invalid");
    }
    if (!active) throw new Error("component.tool_port_retired");
  };
  let active = true;
  const settle = async <T>(request: { component_id: string; instance_id: string }, operation: () => Promise<T>) => {
    scope(request);
    const result = await operation();
    scope(request);
    return result;
  };
  providers.set(runtime, Object.freeze({
    networkReferenceAvailable: provider.networkReferenceAvailable,
    openReference: request => settle(request, () => provider.openReference(request)),
    releaseReference: request => settle(request, () => provider.releaseReference(request)),
    openNetworkReference: request => settle(request, () => provider.openNetworkReference(request)),
    ...(provider.openCanonicalFileReference === undefined ? {} : {
      openCanonicalFileReference: (request: CanonicalFileMediaSourceOpenRequest) =>
        settle(request, () => provider.openCanonicalFileReference!(request)),
    }),
    ...(provider.openLocalFileReference === undefined ? {} : {
      openLocalFileReference: (request: LocalFileMediaSourceOpenRequest) =>
        settle(request, () => provider.openLocalFileReference!(request)),
    }),
    ...(provider.resolveFingerprint === undefined ? {} : {
      resolveFingerprint: (request: MediaSourceFingerprintRequest) =>
        settle(request, () => provider.resolveFingerprint!(request)),
    }),
  }));
  // Keep a retired binding present so no late author call falls back to Desktop IPC.
  return () => { active = false; };
}

export function componentMediaSourceProvider(
  runtime: ComponentAuthorRuntimePort,
): ComponentMediaSourceProvider | undefined {
  return providers.get(runtime);
}

export function componentMediaAvailableFeatureSlices(
  runtime: ComponentAuthorRuntimePort,
  declared: ReadonlyArray<string>,
): ReadonlyArray<string> {
  const provider = providers.get(runtime);
  if (provider === undefined) return declared;
  return Object.freeze(declared.filter(slice =>
    slice !== "video.danmaku.fetch" && (!slice.endsWith(".source.network") || provider.networkReferenceAvailable)));
}

export function assertComponentMediaFeatureAvailable(
  runtime: ComponentAuthorRuntimePort,
  featureSlice: string,
): void {
  if (!componentMediaAvailableFeatureSlices(runtime, [featureSlice]).includes(featureSlice)) {
    throw Object.assign(new Error("component.standard_tool_feature_unavailable"), {
      code: "component.standard_tool_feature_unavailable",
    });
  }
}
