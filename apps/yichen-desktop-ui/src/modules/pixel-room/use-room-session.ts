import type { PixelRoomActivityProjection } from "./contracts.js";
import { createWorldAssetPort, type WorldAssetPort } from "./world-assets.js";
import type { WorldRoomHostPorts } from "./world-ports.js";
import { useRoomSessionCore, type RoomSessionComposition } from "./use-room-session-core.js";
import { loadPublishedWorld, loadWorld, publishWorld, saveSharedWorld, saveWorld } from "./world-storage.js";

export { roomError } from "./use-room-session-core.js";

export const desktopRoomSessionComposition: RoomSessionComposition = Object.freeze({
  createAssets: (ownerId, mode) => createWorldAssetPort(ownerId, { mode }),
  local: Object.freeze<NonNullable<RoomSessionComposition["local"]>>({
    load: (ownerId, channel) => channel === "draft" ? loadWorld(ownerId) : (loadPublishedWorld(ownerId) ?? loadWorld(ownerId)),
    publishedRevision: (ownerId) => loadPublishedWorld(ownerId)?.revision ?? 0,
    save(ownerId, world, options, onDraftSaved) {
      if (!options.editing && !options.publish) {
        const live = saveSharedWorld(ownerId, world, { expectedRevision: options.publishedRevision }).world;
        return { world: live, publishedRevision: live.revision };
      }
      const draft = saveWorld(ownerId, world, { expectedRevision: options.revision }).world;
      onDraftSaved(draft);
      const publishedRevision = options.publish
        ? publishWorld(ownerId, draft, { expectedRevision: loadPublishedWorld(ownerId)?.revision ?? 0 }).world.revision
        : options.publishedRevision;
      return { world: draft, publishedRevision };
    },
  }),
});

/** The original Desktop fallback stays at this composition boundary. */
export function useRoomSession(ownerId: string, host: WorldRoomHostPorts | undefined, assetPort: WorldAssetPort | undefined,
  fallbackActivity: (signal: AbortSignal) => Promise<PixelRoomActivityProjection | null>) {
  return useRoomSessionCore(ownerId, host, assetPort, fallbackActivity, desktopRoomSessionComposition);
}
