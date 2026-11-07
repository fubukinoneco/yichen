import type { WorldAssetPort, WorldOpenedImage } from "./world-assets.js";
import type { WorldRoomSession } from "./world-session.js";

export const WORLD_VIEW_MAX_PIXELS = 8_388_608;
export const WORLD_VIEW_MAX_IMAGES = 256;
const WORLD_VIEW_IDLE_MAX_PIXELS = 2_097_152;
const WORLD_VIEW_IDLE_MAX_IMAGES = 32;
const WORLD_VIEW_NEGATIVE_CACHE_LIMIT = 256;

/** One low-priority static load at a time; reused frames stay leased for the view. */
export function createWorldViewAssetPort(
  base: WorldAssetPort,
  session: WorldRoomSession,
): WorldAssetPort {
  const cache = new Map<
    string,
    { image: WorldOpenedImage; references: number; pixels: number }
  >();
  const unavailable = new Set<string>();
  let tail: Promise<unknown> = Promise.resolve();
  let disposed = false;
  let pixels = 0;
  const rememberUnavailable = (assetRef: string) => {
    unavailable.delete(assetRef);
    unavailable.add(assetRef);
    if (unavailable.size > WORLD_VIEW_NEGATIVE_CACHE_LIMIT) {
      const oldest = unavailable.values().next().value;
      if (oldest !== undefined) unavailable.delete(oldest);
    }
  };
  const evictUnused = (
    maxPixels: number,
    maxImages: number,
    incomingPixels = 0,
    incomingImages = 0,
  ) => {
    const fits = () =>
      cache.size + incomingImages <= maxImages &&
      pixels + incomingPixels <= maxPixels;
    for (const [key, item] of cache) {
      if (fits()) break;
      if (item.references !== 0) continue;
      cache.delete(key);
      pixels -= item.pixels;
      item.image.release();
    }
    return fits();
  };
  const trim = () =>
    evictUnused(WORLD_VIEW_IDLE_MAX_PIXELS, WORLD_VIEW_IDLE_MAX_IMAGES);
  return {
    importImage: (blob, name, signal) => base.importImage(blob, name, signal),
    open(assetRef, signal) {
      const work = async (): Promise<WorldOpenedImage | null> => {
        if (disposed || signal?.aborted || !session.visible) return null;
        let record = cache.get(assetRef);
        if (record === undefined) {
          if (unavailable.has(assetRef)) {
            rememberUnavailable(assetRef);
            return null;
          }
          // Even a one-pixel image cannot be admitted when all slots are held.
          if (
            !evictUnused(WORLD_VIEW_MAX_PIXELS, WORLD_VIEW_MAX_IMAGES, 1, 1)
          ) {
            rememberUnavailable(assetRef);
            return null;
          }
          let image: WorldOpenedImage | null | undefined;
          try {
            image = await session.request(
              `static-image:${assetRef}`,
              (ownedSignal) => base.open(assetRef, ownedSignal),
              { onDiscard: (image) => image?.release() },
            );
          } catch (error) {
            if (!disposed && !signal?.aborted && session.visible)
              rememberUnavailable(assetRef);
            throw error;
          }
          if (disposed || signal?.aborted || !session.visible) {
            image?.release();
            return null;
          }
          if (image == null) {
            if (image === null) rememberUnavailable(assetRef);
            return null;
          }
          const incomingPixels = image.width * image.height;
          if (
            !Number.isSafeInteger(incomingPixels) ||
            incomingPixels < 1 ||
            incomingPixels > WORLD_VIEW_MAX_PIXELS ||
            !evictUnused(
              WORLD_VIEW_MAX_PIXELS,
              WORLD_VIEW_MAX_IMAGES,
              incomingPixels,
              1,
            )
          ) {
            image.release();
            rememberUnavailable(assetRef);
            return null;
          }
          record = { image, references: 0, pixels: incomingPixels };
          pixels += incomingPixels;
        } else {
          cache.delete(assetRef);
        }
        // Map insertion order is the LRU order; active leases are never evicted.
        cache.set(assetRef, record);
        record.references += 1;
        const owned = record;
        let released = false;
        trim();
        return {
          ...record.image,
          release() {
            if (released) return;
            released = true;
            owned.references -= 1;
            trim();
          },
        };
      };
      const result = tail.then(work);
      tail = result.catch(() => undefined);
      return result;
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      for (const record of cache.values()) record.image.release();
      cache.clear();
      unavailable.clear();
      pixels = 0;
    },
    snapshot: () => base.snapshot(),
  };
}
