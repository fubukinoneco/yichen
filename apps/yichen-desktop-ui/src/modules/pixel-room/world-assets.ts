import { loadPixelRoomAsset, savePixelRoomAssetForAttachment } from "./room-assets.js";
import {
  createWorldAssetPortCore,
  type WorldAssetPort,
  type WorldAssetPortOptions,
  type WorldImageBackend,
} from "./world-assets-core.js";

export * from "./world-assets-core.js";

/** Desktop alone selects the existing owner-scoped local binary database. */
export function createWorldAssetPort(personId: string, options: WorldAssetPortOptions = {}): WorldAssetPort {
  const backend = options.backend ?? ((options.mode ?? "personal") === "personal" ? localBackend(personId) : undefined);
  return createWorldAssetPortCore({ ...options, ...(backend === undefined ? {} : { backend }) });
}

function localBackend(personId: string): WorldImageBackend {
  return {
    async save(request, signal) {
      throwIfAborted(signal);
      return savePixelRoomAssetForAttachment(personId, { kind: "image", ...request });
    },
    async load(assetRef, signal) {
      throwIfAborted(signal);
      const asset = await loadPixelRoomAsset(personId, assetRef);
      if (asset === null) return null;
      return { asset, release: () => asset.bytes.fill(0) };
    },
  };
}

function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new DOMException("The pixel room image operation was cancelled.", "AbortError");
}
