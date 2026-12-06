import { invokeDesktopCommand } from "./ipc-client.js";
import type { AvatarCrop } from "../../../../core/beichen_hub/native_ui/avatar-crop.js";

export type { AvatarCrop } from "../../../../core/beichen_hub/native_ui/avatar-crop.js";

export const VISUAL_IMAGE_MAX_BYTES = 16 * 1024 * 1024;
export const visualImageExtensions = ["gif", "jpeg", "jpg", "png", "webp"];

const ASSET_ID_PATTERN = /^visual-[0-9a-f]{32}$/;
const OWNER_ID_PATTERN = /^[A-Za-z0-9._:-]{1,320}$/;

export type VisualImageAssetOwner = Readonly<{
  kind: "global" | "instance";
  id: string;
}>;

export type VisualImageAssetDescriptor = Readonly<{
  asset_id: string;
  mime_type: string;
  size_bytes: number;
  display_name: string;
}>;

export function importVisualImageAsset(
  owner: VisualImageAssetOwner,
  itemRef: string,
  avatarCrop?: AvatarCrop,
): Promise<VisualImageAssetDescriptor> {
  validateOwner(owner);
  if (!/^[A-Za-z0-9._:-]{1,128}$/.test(itemRef)) {
    return Promise.reject(new Error("visual.image_reference_invalid"));
  }
  if (avatarCrop !== undefined) {
    if (owner.kind !== "global" || !/^profile\.avatar:[0-9a-f]{64}$/.test(owner.id)) {
      return Promise.reject(new Error("visual_asset.avatar_crop_owner_invalid"));
    }
    const { source_width: width, source_height: height, x, y, size } = avatarCrop;
    if (
      Object.keys(avatarCrop).sort().join(",") !== "size,source_height,source_width,x,y" ||
      ![width, height, x, y, size].every(Number.isSafeInteger) ||
      width < 1 || height < 1 || width > 8192 || height > 8192 || width * height > 32_000_000 ||
      size < 1 || size > Math.min(width, height) || x < 0 || y < 0 || x > width - size || y > height - size
    ) {
      return Promise.reject(new Error("profile.avatar_crop_invalid"));
    }
  }
  return invokeDesktopCommand("visual_asset_import", "visual_asset.import", {
    owner_kind: owner.kind,
    owner_id: owner.id,
    item_ref: itemRef,
    ...(avatarCrop === undefined ? {} : { avatar_crop: avatarCrop }),
  });
}

export async function importVisualImageDirectory(
  owner: VisualImageAssetOwner,
  itemRef: string,
  maxAssets: number,
): Promise<readonly VisualImageAssetDescriptor[]> {
  validateOwner(owner);
  if (
    !/^[A-Za-z0-9._:-]{1,128}$/.test(itemRef) ||
    !Number.isSafeInteger(maxAssets) ||
    maxAssets < 1 ||
    maxAssets > 32
  ) {
    throw new Error("visual.image_directory_request_invalid");
  }
  const result = await invokeDesktopCommand<
    Readonly<{
      owner_kind: VisualImageAssetOwner["kind"];
      owner_id: string;
      item_ref: string;
      max_assets: number;
    }>,
    Readonly<{
      assets: readonly VisualImageAssetDescriptor[];
      direct_children_only: boolean;
    }>
  >("visual_asset_import_directory", "visual_asset.import_directory", {
    owner_kind: owner.kind,
    owner_id: owner.id,
    item_ref: itemRef,
    max_assets: maxAssets,
  });
  if (
    result.direct_children_only !== true ||
    result.assets.length === 0 ||
    result.assets.length > maxAssets
  ) {
    throw new Error("visual.image_directory_response_invalid");
  }
  return result.assets;
}

export async function deleteVisualImageAsset(
  assetId: string,
  expectedOwner: VisualImageAssetOwner,
): Promise<void> {
  validateAssetId(assetId);
  validateOwner(expectedOwner);
  await invokeDesktopCommand("visual_asset_delete", "visual_asset.delete", {
    owner_kind: expectedOwner.kind,
    owner_id: expectedOwner.id,
    asset_id: assetId,
  });
}

export async function deleteVisualImagesForOwner(
  owner: VisualImageAssetOwner,
): Promise<void> {
  validateOwner(owner);
  await invokeDesktopCommand(
    "visual_asset_delete_owner",
    "visual_asset.delete_owner",
    {
      owner_kind: owner.kind,
      owner_id: owner.id,
    },
  );
}

export function visualImageAssetUrl(assetId: string): string {
  validateAssetId(assetId);
  const path = encodeURIComponent(assetId);
  return isWindowsOrAndroid()
    ? `http://yichen-visual.localhost/${path}`
    : `yichen-visual://localhost/${path}`;
}

export function unreferencedVisualImageAssetIds(
  previousAssetIds: readonly string[],
  retainedAssetIds: readonly string[],
  pendingAssetIds: ReadonlySet<string>,
): readonly string[] {
  const retained = new Set(retainedAssetIds);
  const obsolete = new Set<string>();
  for (const assetId of [...previousAssetIds, ...pendingAssetIds]) {
    validateAssetId(assetId);
    if (!retained.has(assetId)) obsolete.add(assetId);
  }
  return [...obsolete];
}

export function mergeVisualImageAssetIdsForImport(
  mode: "color" | "image" | "slideshow",
  currentAssetIds: readonly string[],
  importedAssetIds: readonly string[],
): readonly string[] {
  for (const assetId of [...currentAssetIds, ...importedAssetIds]) {
    validateAssetId(assetId);
  }
  return mode === "slideshow"
    ? [...currentAssetIds, ...importedAssetIds]
    : importedAssetIds.slice(0, 1);
}

export function failedVisualImageCleanupIds(
  assetIds: readonly string[],
  results: readonly PromiseSettledResult<unknown>[],
): readonly string[] {
  return assetIds.filter((assetId, index) => {
    validateAssetId(assetId);
    return results[index]?.status !== "fulfilled";
  });
}

function validateOwner(owner: VisualImageAssetOwner): void {
  if (!OWNER_ID_PATTERN.test(owner.id)) {
    throw new Error("visual.image_owner_invalid");
  }
}

function validateAssetId(assetId: string): void {
  if (!ASSET_ID_PATTERN.test(assetId)) {
    throw new Error("visual.image_identity_invalid");
  }
}

function isWindowsOrAndroid(): boolean {
  const agent = globalThis.navigator?.userAgent ?? "Windows";
  return /Windows|Android/i.test(agent);
}
