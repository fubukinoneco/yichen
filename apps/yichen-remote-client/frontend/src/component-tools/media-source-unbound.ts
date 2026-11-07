import type {
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenRequest,
  MediaSourceOpenResult,
  MediaSourceReleaseRequest,
  MediaSourceReleaseResult,
  NetworkMediaSourceOpenRequest,
  NetworkMediaSourceOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";

const unbound = () => Promise.reject(Object.assign(new Error("component.media_provider_unbound"), {
  code: "component.media_provider_unbound",
}));

// The thin bundle aliases only the original Desktop source leaf here. A captured
// runtime provider must override it; missing native media never acquires Host IPC.
export function openMediaSourceReference(_request: MediaSourceOpenRequest): Promise<MediaSourceOpenResult> {
  return unbound();
}

// Owner-native browse leases do not become thin canonical-file locators.
export function openLocalFileMediaSourceReference(_request: LocalFileMediaSourceOpenRequest): Promise<MediaSourceOpenResult> {
  return unbound();
}

export function releaseMediaSourceReference(_request: MediaSourceReleaseRequest): Promise<MediaSourceReleaseResult> {
  return unbound();
}

export function openNetworkMediaSourceReference(_request: NetworkMediaSourceOpenRequest): Promise<NetworkMediaSourceOpenResult> {
  return unbound();
}
