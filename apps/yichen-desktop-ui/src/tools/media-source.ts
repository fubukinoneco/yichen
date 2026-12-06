import type {
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenRequest,
  MediaSourceOpenResult,
  MediaSourceReleaseRequest,
  MediaSourceReleaseResult,
  NetworkMediaSourceOpenRequest,
  NetworkMediaSourceOpenResult,
} from "../../../../.tmp/yichen-contracts/index.js";

import { invokeDesktopCommand } from "../platform/ipc-client.js";

const OPEN_COMMAND = "media_source.open";
const OPEN_LOCAL_FILE_COMMAND = "media_source.open_local_file";
const OPEN_NETWORK_COMMAND = "media_source.open_network";
const RELEASE_COMMAND = "media_source.release";

export function openMediaSourceReference(
  request: MediaSourceOpenRequest,
): Promise<MediaSourceOpenResult> {
  return invokeDesktopCommand<MediaSourceOpenRequest, MediaSourceOpenResult>(
    "media_source_open",
    OPEN_COMMAND,
    request,
  );
}

export function openLocalFileMediaSourceReference(
  request: LocalFileMediaSourceOpenRequest,
): Promise<MediaSourceOpenResult> {
  return invokeDesktopCommand<LocalFileMediaSourceOpenRequest, MediaSourceOpenResult>(
    "media_source_open_local_file", OPEN_LOCAL_FILE_COMMAND, request,
  );
}

export function releaseMediaSourceReference(
  request: MediaSourceReleaseRequest,
): Promise<MediaSourceReleaseResult> {
  return invokeDesktopCommand<
    MediaSourceReleaseRequest,
    MediaSourceReleaseResult
  >("media_source_release", RELEASE_COMMAND, request);
}

export function openNetworkMediaSourceReference(
  request: NetworkMediaSourceOpenRequest,
): Promise<NetworkMediaSourceOpenResult> {
  return invokeDesktopCommand<
    NetworkMediaSourceOpenRequest,
    NetworkMediaSourceOpenResult
  >("media_source_open_network", OPEN_NETWORK_COMMAND, request);
}
