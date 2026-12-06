import { reconcilePixelRoomAssets, type PixelRoomAssetReconcileResult } from "./room-assets.js";
import { discardRetiredWorldStorage, type WorldStorage } from "./world-storage.js";

/** Run once after resolving the local personal source, never for a trusted-device entry. */
export async function cleanupRetiredPersonalRoomBrowserData(
  ownerId: string,
  mode: "personal" | "trusted_device",
  options: Readonly<{ storage?: WorldStorage | null; reconcile?: typeof reconcilePixelRoomAssets }> = {},
): Promise<PixelRoomAssetReconcileResult | null> {
  if (mode !== "personal") return null;
  discardRetiredWorldStorage(ownerId, options.storage);
  return (options.reconcile ?? reconcilePixelRoomAssets)(ownerId, []);
}
